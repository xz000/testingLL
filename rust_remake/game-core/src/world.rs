//! 世界/对局 —— 确定性的核心模拟。
//!
//! `World` 在固定步长下推进，玩家输入（设定移动目标）来自 `WorldInput`。
//! 核心大量使用定点数，但部分状态及计算仍使用浮点数；跨平台逐帧一致性
//! 需要结合具体运算与构建验证（见 NETWORK_DETERMINISM_AUDIT.md）。

use crate::balance::Balance;
use crate::fix::{Fix64, Vec2};
use crate::player::{BuffKind, Cmd, Kick, KickKind, PhoenixMark, Player};
use crate::rng::Rng;
use crate::skill::{SkillEffect, SkillId, DefTable};

/// 场地收缩参数（复刻原版 `AreaScript` 的量级，稍加快以体现压迫感）。数值权威源见 [`crate::balance::Balance`]。
pub const START_RADIUS: f64 = Balance::default().start_radius;
/// 出界伤害：球心距圆点 > 圈半径时，每帧扣除的 HP / 秒。
/// 圈外 = 熔岩（098b 语义统一，D8/M5）：踩上（出圈）每秒受 `Uo×10` 伤害。
pub const LAVA_HURT: f64 = Balance::default().out_hurt;
/// 兼容旧名（测试引用）。
pub const OUT_HURT: f64 = LAVA_HURT;
/// E3/E3b 撒出的扇形子弹（原版 `SABulletScript`）的伤害与射程。
pub const SABULLET_DAMAGE: f64 = Balance::default().sabullet_damage;
pub const SABULLET_RANGE: f64 = Balance::default().sabullet_range;
/// 暗物质（S018A）的**伤害**半径：098c `hc` 里 `Rr<$57E40`（=360000=600²）是**拉拽**半径（600，
/// 已存于 `SkillGrowth::radius`）；伤害另有更小的门限 `Rr<75000` → √75000 ≈ 273.9。
/// 两者不同，故伤害半径单独用此常量（引自 098c JASS `hc`）。
pub const DARK_MATTER_DAMAGE_RADIUS: f64 = 273.86;

/// 每个玩家当前帧的输入。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerInput {
    /// 若为 `Some(pos)`，则令该玩家朝 `pos` 直线移动。
    pub set_target: Option<Vec2>,
    /// 若为 `Some((skill, target))`，则尝试对该技能施法（target 为点目标/朝向）。
    pub cast: Option<(SkillId, Option<Vec2>)>,
    /// 本帧新压入的 shift 指令（可批量）；由 `World` 全部入队，随后按施法节奏依次执行。
    pub queued: Vec<Cmd>,
    /// 若为 true，则本帧先清空该玩家在 `World` 中的命令队列（S 清队 / 普通即时操作打断）。
    pub clear_queue: bool,
    /// 若为 true，则本帧清除该玩家的移动目标（停止移动；S 停手）。
    pub stop_move: bool,
    /// 本帧是否收到新的点地指令。凤凰转向和解除回溯后的移动等待使用此边沿。
    pub phoenix_order: bool,
}

/// 一整帧里所有玩家的输入。
pub type InputSlice = Vec<PlayerInput>;

/// 收缩默认总时长（秒）：满员时从开始收缩到缩到 0。90 ≈ 098c 1 人局 9 环 × `wo`=10s。
pub(crate) const DEFAULT_SHRINK_TOTAL_SECS: f64 = 90.0;

/// 场上一个飞行物 / 延时区域（石头、弹体、导弹、激光线、幻象假身）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Projectile {
    /// 所有者（用于免疫自身伤害）
    pub owner: u32,
    pub kind: ProjectileKind,
    pub pos: Vec2,
    pub alive: bool,
}

/// 一次爆炸结算参数（石头 / 导弹通用）。
struct ProjExplosion {
    pos: Vec2,
    owner: u32,
    radius: Fix64,
    damage: Fix64,
    bomb_force: Fix64,
}

/// 弹体的「反射类别」——098c `Ev` 的等价物（仅 S005 反射盾用）。
///
/// 依据 `fC`(15054)：
/// ```text
/// if Ev[Vr]==9 or Ev[Vr]==na or (nv[Vr]==1 and not Hr[Vr]) then return false end
/// ... v' = v - 2(v·n)n（镜面反射）...
/// if nv[Vr]!=1 and Ev[Vr]!=2 and Ev[Vr]!=16 and Ev[Vr]!=Xa and Ev[Vr]!=17 then Vv[Vr]=Vv[nr] end
/// if Ev[Vr]==2 then <转回程> end
/// ```
/// （`Ev` 数值映射经 Select-String 核对：`2`=S004 回旋镖、`3`=S003 追踪、`16`=S008B 岩浆、
///  `Xa=15`=S019 链弹、`17`=S017B 双生弹、`na=14`=S018 引力/力场等；`9`=S009 分裂。）
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ProjClass {
    /// 默认：可被反射，反射后**归属改为盾主**（如 S000 火球 / S003 追踪 Ev=3）。
    ReflectTransfer,
    /// **不反射**：098c `Ev==na`(14)（S018 引力/力场）。
    /// ❗ `fC` 还排除 `Ev==9`，但 **`Ev=9` 全图从未被设置**（死条件）——S009 实为 `Ev=0` ⇒ **可反射**。
    NoReflect,
    /// S004 回旋镖（Ev=2）：反射后转入回程，**不改归属**。
    Boomerang,
    /// S008B 岩浆（Ev=16）：可反射但**不改归属**。
    Magma,
    /// S019 链弹（Ev=15）：可反射但**不改归属**。
    RedChain,
    /// S017B 双生弹（Ev=17）：可反射但**不改归属**。
    Twin,
    /// 不参与玩家/盾碰撞的弹体（如 S014 回血球）：不会被反射。
    Inert,
}

/// 弹体的 S005 反射类别（098c `fC` 的 `Ev` 过滤 + 改归属规则）。
///
/// **真值**（`098c/out/war3map.j` 全位检）：`Ev` 仅这 7 处被设置——`2`=S004、`3`=S003、`8`=S008A、`16`=S008B、
/// `na(14)`=S018、`Xa(15)`=S019、`17`=S017B；**其余（S000/S002/S009/S014/S015/S016…）均为 0**。`Ev==9` 从未出现。
/// `fC`：不反射 `Ev∈{9,na}` 或非硬体单位；**改归属**排除 `Ev∈{2,16,Xa,17}`。⇒ 实际只有 **S018** 不反射。
fn proj_class(
    id: crate::skill::SkillId,
    alt: bool,
    proj: crate::skill::W098bProjKind,
    on_hit: crate::skill::W098bOnHit,
) -> ProjClass {
    use crate::skill::{SkillId, W098bOnHit, W098bProjKind};
    if id == SkillId::S018 {
        ProjClass::NoReflect // Ev==na(14)
    } else if proj == W098bProjKind::Boomerang {
        ProjClass::Boomerang // Ev==2
    } else if id == SkillId::S008 && alt {
        ProjClass::Magma // Ev==16
    } else if on_hit == W098bOnHit::RedChain {
        ProjClass::RedChain // Ev==Xa(15)
    } else if id == SkillId::S017 && alt {
        ProjClass::Twin // Ev==17
    } else {
        ProjClass::ReflectTransfer // 含 S009（Ev=0）、S003（Ev=3）、S000/S002/S014/S015/S016 等
    }
}

/// 链（Tether）的锚点：术士玩家或静态障碍（柱子）。
///
/// 098c 把链挂在施法者的 `Fv` 上、指向命中对象（class1 术士或 class3 柱子，raw `war3map.j` 4286）。
/// 我方用稳定 id 引用柱子（`remove` 不变索引，S013A 换位只改 `pos`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TetherAnchor {
    Player(u32),
    Obstacle(u32),
}

/// 链的拉拽模式（098c `DA` 主循环 4294-4323）：
/// - `TargetToOwner`：拉目标向施法者（蓝链命中术士，4312）；
/// - `OwnerToAnchor`：拉施法者向锚点（蓝链命中柱子 4321 / 红链命中敌人 4298）；
/// - `None`：无拉拽（红链命中队友/柱子，只做 `YI` 切割）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TetherPull {
    TargetToOwner,
    OwnerToAnchor,
    None,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum ProjectileKind {
    /// 延时爆炸的石头：倒计时结束对半径内造成伤害+击退
    Rock {
        fuse: Fix64,
        radius: Fix64,
        damage: Fix64,
        bomb_force: Fix64,
    },
    /// 幻象假身：在场上停留一段时间后消失（纯迷惑，无伤害）
    Decoy { radius: Fix64, lifetime: Fix64 },
    /// 直射弹体：沿固定方向飞，命中最近的目标造成伤害后消失。
    Bullet {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        remaining: Fix64, // 剩余飞行距离（射程）
    },
    /// 追踪导弹：每帧朝目标全速直追，命中（或射程耗尽）后在其位置爆炸伤+击退。
    Missile {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        remaining: Fix64,
    },
    /// 回旋镖（D2）：持有速度矢量，每帧朝施法者加速回飞（原版 BoomerangScript）；撞障碍反弹；命中爆炸伤+击退。
    Boomerang {
        vel: Vec2,
        accelerate: Fix64,
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        life: Fix64,
        owner_pos: Vec2, // 用于回飞拉拽的施法者位置
    },
    /// 双香蕉曲线弹（D4）：沿方向飞行并朝固定角速度旋转（曲线），命中爆炸伤+击退。
    Banana {
        dir: Vec2,
        speed: Fix64,
        turn: Fix64, // 每帧旋转角（弧度），为正则顺时针、负则逆时针
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        life: Fix64,
    },
    /// 滚动火球（E1b 掷弹 StoneShot）：沿定速直线滚动，接触范围内的敌人持续掉血（DoT）。
    Rolling {
        dir: Vec2,
        speed: Fix64,
        damage_per_sec: Fix64,
        radius: Fix64,
        remaining: Fix64, // 剩余飞行距离（射程）
    },
    /// 撒弹线（E3/E3b）：沿方向飞行的线，到目标/沿途把扇形弹撒出去。
    ScatterLine {
        dir: Vec2,
        speed: Fix64,
        remaining: Fix64, // 剩余飞行距离
        scatter: ScatterKind,
    },
    /// 链式/跳弹镖（T1b/T3/TestLeech）：全速直追最近敌人，命中后跳跃到下一个（或吸血、衰减伤害）。
    Chain {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        heal: Fix64,       // 每次命中给施法者的回血量（T1b/TestLeech；0=无）
        ratio: Fix64,      // 本次命中伤害倍率（T3 衰减用；1 起）
        ratio_decay: Fix64,// 每次跳跃衰减量（T3；0=不衰减）
        life: Fix64,       // 剩余飞行时间/总生存（两跳之间到不了新目标则自然消失）
        last_target: u32,  // 上次目标（避免立刻跳回），用 u32::MAX 表示无
        owner: u32,
        max_chain: u32,    // 最多链跳次数（含首次命中后继续跳的累计上限；防止“吸血/跳弹”无限往返）
        hit_count: u32,    // 已命中次数；达到 max_chain 即消失
        turn_delay: Fix64, // 转镖（TestLeech）：初始沿直线飞行这段时间后，才开始追踪最近敌人（>0 为剩余延迟）
    },
    /// 蓄力跳弹·直线炸弹（T3b）：沿方向飞行，命中玩家→伤+推+累计 damageplus+生成回返镖；
    /// 射程耗尽没命中→damageplus 归零。
    BonusBomb {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        remaining: Fix64,
        owner: u32,
    },
    /// 回返镖（T3b）：全速向施法者返回，到位即刷新其蓄力跳弹的冷却并自毁。能命中敌人则伤+推。
    Returner {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        owner: u32,
    },
    /// 回拉/束缚线（S019 锁链）：把锚点与施法者相连，每帧按 `pull` 拉拽 + 持续掉血（beam 时额外沿线切割）。
    ///
    /// 098c：持续效果在 `DA` 主循环（raw 4285-4341），不在弹体回调；命中回调 `Sc`/`sc` 只建立
    /// `Fv[caster]=hit` 并销毁弹体。`remaining` 对应 098c 的定时断链（仅红链命中队友/柱子时
    /// `LO(Pc, 4.5×jn)`，raw 7265）：`None` = 无定时（蓝链任意锚点 / 红链敌人）。
    Tether {
        owner: u32,
        anchor: TetherAnchor,
        damage_per_sec: Fix64,
        /// `beam` 沿线切割的每秒伤害（098c 红链 `YI`：`.7+.3×Yr`/je，仅队友/柱子锚点）。
        beam_dps: Fix64,
        pull: TetherPull,
        /// `None` = 无自然断裂（蓝柱链 / 蓝术士链 / 红敌链）；`Some(t)` = t 秒后断（红链队友/柱子）。
        remaining: Option<Fix64>,
        beam: bool,
        /// 形态（仅客户端视觉用）：`false`=Hook（蓝链，098c `DRAM`）/ `true`=Induction（红链，`DRAL`/`AFOD`）。
        /// 红链打**敌人**时 `beam=false` 但仍是红形态 —— 故颜色不能只看 `beam`。
        red: bool,
    },
    /// 镜像分身（C 栏）：跟随施法者、模仿移动并周期施放火球的分身。
    /// `offset` 为相对施法者的固定偏移；`fire_timer` 倒计时到 0 则向最近敌人发射火球（伤害 = `fire_dmg`）。
    Clone {
        owner: u32,
        offset: Vec2,
        fire_timer: Fix64,
        fire_cd: Fix64,
        fire_dmg: Fix64,
        remaining: Fix64,
    },
    /// 引力场（Y3）：飞行场持续把附近敌人吸向场中心。
    Gravity {
        dir: Vec2,
        speed: Fix64,
        radius: Fix64,
        pull_speed: Fix64,
        /// 每秒伤害（098c 黑洞 mc：伤敌 0.3+0.2×L；A 形态持有，B 形态用力场 Star）。
        damage_per_sec: Fix64,
        remaining: Fix64,
    },
    /// 星域持续伤（Y3b）：静态区域，范围内敌掉血、对施法者回血。
    Star {
        owner: u32,
        radius: Fix64,
        damage_per_sec: Fix64,
        heal_per_sec: Fix64,
        remaining: Fix64,
        /// 力场形态（B4-Y）：治疗范围内全部队友（否则只奶 owner）。
        heal_team: bool,
    },
    /// 束缚线（Y2b）：两点反向收拢；交汇成线时线上的敌人被束缚。
    BindLine {
        dir: Vec2,
        speed: Fix64,
        count: u32,
        fired: u32,
        bind_time: Fix64,
        from: Vec2,
        end: Vec2,
    },
    /// 撞击迟缓弹（Y2）：直线飞行，命中→伤害 + 沿弹-目标方向推离。
    PushBullet {
        dir: Vec2,
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        remaining: Fix64,
    },
    /// 098b 名册弹体（M1/M2：S000/S003/S004/S008/S009/S014/S015/S016）。运动学见 `W098bProjKind`；
    /// 命中统一走 KI/FI 结算（FI 伤害 + KI 击退，PORT_098B_DECISIONS.md D3/M1）。
    W098b {
        /// 运动学形态。
        proj: crate::skill::W098bProjKind,
        /// 当前速度矢量（回旋镖回程时朝施法者加速；弹跳弹命中后重定向）。
        vel: Vec2,
        /// 弹速标量（Homing 全速直追用）。
        speed: Fix64,
        radius: Fix64,
        /// 剩余寿命（秒）。
        remaining: Fix64,
        /// 出程时长（Boomerang 出/回分界 = life/2）。
        life: Fix64,
        /// FI 伤害系数 gX（随施法等级已求值；Bounce 每跳 ×0.8）。
        gx: Fix64,
        /// 击中柱子时的伤害。默认 = `gx`；S008B 岩浆例外：098c `VB` 柱分支 `mI(nr,Vr,$A+2*Xv,.8)`
        /// ⇒ **固定 `10+2L`**（与直伤/爆炸的 `3+1.5L` 不同，故单存一份；spawn 时按等级算好）。
        pillar_dmg: Fix64,
        /// KI 击退系数 JI。
        kb_ji: Fix64,
        /// 命中点燃 DoT 总量（无则 None）。
        ignite: Option<Fix64>,
        /// AoE 爆炸半径（陨石 200；None=单体命中）。命中或寿命尽时触发。
        blast: Option<Fix64>,
        /// Homing：锁定目标玩家 id；Bounce：上一跳命中的玩家 id（跳过）。
        /// TwinSilence：同一施法的配对编号，按 owner 分配。
        /// CarrySelf：原施法者 id，反射改变 owner 时保留。
        target: Option<u32>,
        /// Boomerang 是否已转入回程。
        /// 回旋镖（S004）飞行阶段；非回旋镖恒 `Out`。
    bob_phase: BoomerangPhase,
        /// 命中副作用（S017 残废 / S019 拉拽；默认 Ki）。
        on_hit: crate::skill::W098bOnHit,
        /// 副作用时长（growth.duration 求值：残废 (4+0.25L)s / 锁链 0.5s）。
        debuff_dur: Fix64,
        /// 回旋镖横向侧偏速度（098c Wb=300/s，每次施放左右交替；D9 技能手感批）。
        lateral: Fix64,
        /// 回旋镖出程方向（弧线物理的前向轴）。
        forward_dir: Vec2,
        /// 到点碎裂弹片数（S009·目标形态=6；0=不碎裂，B4）。
        burst: u8,
        /// 区域形态侧弹发射间隔（S009·区域；ZERO=不发射，B4）。
        emit_cooldown: Fix64,
        /// 区域形态侧弹当前发射角（螺旋推进，B4）。
        emit_angle: f64,
        /// 回旋镖出程距离（098c cO：前向匀减速到 0 的位置）。
        out_dist: Fix64,
        /// 击中柱子时按 098c `xv` 反弹的**反弹系数**（0=被挡下消失；1=满反弹；S008=.75）。
        /// 反弹的同时仍按 098c 对柱子造成伤害（nx=40 可摧毁）。
        pillar_rest: Fix64,
        pillar_bounce: bool,
        /// 红链（S019B）附加闪电伤害（098c `sc`：目标为友军/柱子时引发，1.0→3.4）；其余技能为 0。
        lightning_dmg: Fix64,
        /// S014B（削弱）的 `bv`/`Nv` 两位（098c 中两者始终同值，故合一）：
        /// · 生成时 `false` → `Av[+2]` 虽为 true，但**同队/自己**的碰撞被 `Nv=false` 挡住（只能打敌人/弹体）；
        /// · 首段寿命（`(1+.1ei)×.12` 秒）到期时 `ic`(13242) 置 `bv=Nv=true` 并续命 `(1+.1ei)` 秒；
        /// · 此时可命中**友军与施法者本人**（`including yourself`）→ `Gn×1.1` + 转向最近敌人，
        ///   同时把 `bv=Nv` 重新置回 `false`（每 cast 最多增益一次，之后不再碰同队）；
        /// · 次段到期 → `IA(nr)` 销毁。其余技能恒 `false`（不参与这套门控）。
        weaken_armed: bool,
        /// AoE 爆炸的距离衰减**地板比例**（098c `pI`/`tI` 的 `QI`）：
        /// 伤害 = `gx × (floor + (1-floor)×(1 - d/r))`。
        /// · S000 火球（`sI`→`pI`）：`floor = 0.15×射程精通`（0=不衰到 0，而是 15%/级）
        /// · S008B 岩浆（`EB`→`tI`）：`floor = 0.5`
        /// 其余带 `blast` 的技能用 0（= 无地板，边缘归 0）。
        blast_floor: Fix64,
        /// AoE 爆炸伤害（098c `Xb`/`Ob`/`EB`）：通常 = `gx`；
        /// S000 带火焰法杖时炸伤是 `Ob` 的 **4.8+0.6L**（≠直伤 5+0.5L）→ 单存一份。
        blast_dmg: Fix64,
        /// AoE 爆炸是否在**自然到寿**时触发（098c `Gv`）：
        /// · S008B 岩浆：`Gv[Nb]=ba` = 爆炸 → `true`
        /// · S000 火球：`Gv[Nb]=Ei=Rb` 只销毁，爆炸写在 `Jv`（`Xb`，即“被打掉时”）→ `false`
        blast_on_expiry: bool,
        /// 该弹体是否为 S000 火球（含分身射出的火球）。
        /// 用途：098c `ib`/`ab`/`Eb` 命中活术士时会给**守护之盾**充能（`set Ha[Vv[nr]]=true`）——
        /// 全文件里只有这三个火球处理器做这件事（`iV[17+24*...]` 只出现在 10293/10335/10406），
        /// 所以不能用“Straight+Ki”一概而论（火焰喷射/弹跳弹的 `hv` 不同，不充能）。
        is_fireball: bool,
        /// S005 反射盾用的逐弹体反射类别（098c `Ev` 等价物）。
        class: ProjClass,
        /// **直伤**覆盖（098c `FB` 12220：S009 父弹命中固定 `mI(nr,Vr,3,1.4)`，
        /// 而 `gx` 是分级伤害、供碎裂出的碎片用）。`None` = 直伤用 `gx`。
        direct_dmg: Option<Fix64>,
        /// S016 弹跳弹的**当前追踪目标**（098c `Fv[nr]`）：重定向（`Fc`）后置位，
        /// 每帧由 `mb` 朝它制导 `vel = .98vel + .02*(speed·dir)`。其余技能恒 `None`。
        chase: Option<u32>,
        /// 逐弹碰撞掩码（098c `Av[3p+1..3]` 的等价物，bit0=单位/bit1=弹体/bit2=障碍）。
        /// 决定与「术士 / 其他弹体 / 柱子」是否参与碰撞（碰撞被挡/参数化见撞障碍分支）。
        col_mask: u8,
        /// S009 分裂的角色（0=普通/无；1=A 父弹；2=A 碎片；3=B 父弹）——驱动发射器与到点碎裂。
        s009_role: u8,
    },
    /// 陨石落点（S008A，098c `iB`/`oB`）：**无飞行弹体**——2D 原生化为「落点定时爆炸」。
    /// 到点由 `oB` 规则结算：范围内异队玩家受 `damage × (1 - d/falloff_denom)` 并击退。
    DelayedBlast {
        /// AOE 半径（098c `qI = 210×√(1+.25×远程精通)`）。
        radius: Fix64,
        /// 中心伤害（098c `Zb` 的 `12+2L`）。
        damage: Fix64,
        /// KI 击退系数 JI。
        kb_ji: Fix64,
        /// 距离衰减分母（098c `400+40×xi`）。
        falloff_denom: Fix64,
        /// 剩余时间（098c `ev=1.35`），到 0 落地爆炸。
        remaining: Fix64,
    },
}

/// 撒弹线的撒弹方式。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum ScatterKind {
    /// E3：到终点一次性撒出一个扇形（`count` 发，角度步进 `step_rad`）。
    Burst { count: u32, step_rad: Fix64, bullet_speed: Fix64 },
    /// E3b：飞行途中每 `interval` 秒撒一发并让方向转 `turn_rad`。
    Periodic {
        count: u32,
        interval: Fix64,
        elapsed: Fix64,
        bullet_speed: Fix64,
        turn_rad: Fix64,
    },
}

/// 没有半径字段的飞行弹体（链镖系 / 撒弹线）用于「撞柱子」判定的碰撞半径。
/// 取值与直射弹 `Bullet` 的常规半径（0.5~0.6）对齐。
const PROJ_HIT_RADIUS_FALLBACK: f64 = 0.5;

// ===== 098b KI/FI 结算参数（PORT_098B_DECISIONS.md D3/M1） =====
/// 098b 击退近似时长（秒）：098b 本体是逐帧衰减（每帧 ×~0.96）的速度累积，
/// M1 以恒速 push 近似；此值与速度封顶共同标定总位移，TODO M2 对齐衰减模型。
const W098B_KB_TIME: f64 = 0.35;/// 098c 击退初速封顶（war3 单位/s）：`(100+魔法)×gx×JI` 在高张力下可达数千，
/// 与移速 210 相比已是 10 倍级——封顶防极端等级把人推出半张图。
const W098B_KB_MAX_SPEED: f64 = 2000.0;
/// 098b 火球点燃时长（秒）：consolidated S000「点燃 2.5×jn」。
const W098B_IGNITE_SECONDS: f64 = 2.5;
/// 098c `mb` 逐帧制导的目标速度（war3 单位/s）：`v=$3E8*.03=30/tick` ⇒ **1000/s**
/// （注意：与弹体初速 900 不同）。S003 追踪弹与 S016 弹跳弹的 `jv=fi=mb` 都用它（`Q=.98Q+.02*v*dir`）。
const W098B_STEER_SPEED: f64 = 1000.0;
/// 098c `Mb`：逐帧制导目标失效后，在 **700**（`$77A10=700²`）内重找**最近敌方**。
const W098B_REFIND_RADIUS: f64 = 700.0;
/// 逐弹碰撞掩码位（098c `Av[3p+1..3]` 的等价物）：与「单位 / 其他弹体 / 障碍（柱）」是否碰撞。
const W098B_COL_UNIT: u8 = 1 << 0;
const W098B_COL_MISSILE: u8 = 1 << 1;
const W098B_COL_OBSTACLE: u8 = 1 << 2;
const W098B_COL_ALL: u8 = W098B_COL_UNIT | W098B_COL_MISSILE | W098B_COL_OBSTACLE;

#[derive(Clone, Copy)]
enum StraightContact {
    Pillar(usize),
    Player(u32, Vec2),
    Shield(u32, Vec2),
}

#[derive(Clone, Copy)]
struct StraightSweep {
    start: Vec2,
    start_time: Fix64,
    tick_fraction: Fix64,
    reflected: bool,
    contact: Option<StraightContact>,
}

impl StraightSweep {
    fn position_at(self, end: Vec2, time: Fix64) -> Vec2 {
        let duration = self.tick_fraction - self.start_time;
        if duration > Fix64::ZERO {
            self.start + (end - self.start) * ((time - self.start_time) / duration)
        } else {
            self.start
        }
    }
}

/// 098c 弹体**逐弹碰撞掩码**（`Av[+1/+2/+3]`：与 英雄 / 弹体 / 障碍(柱) 碰撞；spawn 未设 = false）。
/// 这是 `SKILL_CODE_AUDIT_098c.md`「生成标志逐技能核对表」的**可执行约束**——
/// 防止 S009/S004/S013 那一类“漏读 `Av`”的误读回归。
pub(crate) fn w098b_col_mask(id: crate::skill::SkillId, alt: bool) -> u8 {
    use crate::skill::SkillId::*;
    match (id, alt) {
        // S004 回旋镖 `Ub`：`Av[+1/+3]`（**无 +2**）。
        (S004, _) => W098B_COL_UNIT | W098B_COL_OBSTACLE,
        // S009 A 父弹 `GB`：`Av[+1/+2/+3]`（顶部 `Av[+3]` + else 支 `Av[+1/+2]`）。
        (S009, false) => W098B_COL_ALL,
        // S009 B 父弹 `GB`：仅 `Av[+3]`（**只与障碍碰**）。
        (S009, true) => W098B_COL_OBSTACLE,
        // S013 A 换位 `MB`：`Av[+1/+3]`（**无 +2**）。
        (S013, false) => W098B_COL_UNIT | W098B_COL_OBSTACLE,
        // S013 B 搬运 `pB`：`Av[+2/+3]`（**无 +1**，不命中单位）。
        (S013, true) => W098B_COL_MISSILE | W098B_COL_OBSTACLE,
        // S017B 双生弹 `CC`：仅 `Av[+2]`（只与弹体碰）。
        (S017, true) => W098B_COL_MISSILE,
        // S019 链弹 `uc`/`Uc`：`Av[+1/+3]`（**无 +2**）。
        (S019, _) => W098B_COL_UNIT | W098B_COL_OBSTACLE,
        // 其余（S000/S003/S008B/S014/S015/S016/S017A/S012B…）：三态全开。
        _ => W098B_COL_ALL,
    }
}
/// S009 小子弹生成队列项：(owner, 位置, 速度, gx, 速度标量, 半径, 寿命, kb_ji)。
type SpawnBullet = (u32, Vec2, Vec2, Fix64, Fix64, Fix64, Fix64, Fix64);
/// S009 A 碎片生成队列项：(owner, 位置, 速度, gx, kb_ji)。
type SpawnFragment = (u32, Vec2, Vec2, Fix64, Fix64);
/// 延迟 AoE 队列项：(owner, 中心, 半径, 伤害, ji, 地板, 排除 victim)。
type ExpiryBlast = (u32, Vec2, Fix64, Fix64, Fix64, Fix64, Option<u32>);
/// S009 分裂的逐弹角色：驱动发射器与到点碎裂。
const S009_ROLE_NONE: u8 = 0;
const S009_ROLE_A_PARENT: u8 = 1;
const S009_ROLE_A_FRAGMENT: u8 = 2;
const S009_ROLE_B_PARENT: u8 = 3;

/// 098c 英雄撞柱/撞界的弹性系数 `xv`：`FR` 创建英雄时 `set xv[i]=.5`
/// （war3map_pretty.j:4953 `OO(1,..)` → `nv==1`，4979 `set xv[i]=.5`）。
/// 撞障碍走 `set Q=-Q*xv`（8656/8674）→ 该轴速度**反向 ×0.5（半速反弹）**，切向保留。
/// （投射物另有 `xv=1` 全反射，见弹体撞柱分支。）
const PLAYER_OBS_RESTITUTION: f64 = 0.5;

/// 098c KI 击退初速：`(100 + 目标当前魔法) × gX × Gn[攻] × hn[受] × JI`（单位/秒）。
/// 魔法为挨打回魔的张力值（出生 0 → 基数 100；挨打越多被推越远）。
/// `Gn[攻]` = 攻方伤害成长/灼烧惩罚；`hn[受]` = 受方受伤倍率（`dmg_taken_mult`）；
/// `Hn[受]`（精通击退减免）由 `push_knockback` 内的 `effective_kb_reduction` 承担。
/// 封顶防极端：初速上限 [`W098B_KB_MAX_SPEED`]。
fn warlock_ki_knockback(victim_mana: f64, gx: Fix64, ji: Fix64, atk_gn: f64, vic_hn: f64) -> Fix64 {
    let raw = Fix64::from_num((100.0 + victim_mana) * atk_gn * vic_hn) * gx * ji;
    raw.min(Fix64::from_num(W098B_KB_MAX_SPEED))
}

/// 玩家当前实际速度（单位/秒）：冲刺 / 强制位移（击退·冲锋）/ 自走 + 场效应（引力·回拉）。
/// 对应 098c 的 `(Q[ii],S[ii])`（每 tick 位移）；S003 继承速度与 S016 提前量解算都用它。
fn player_velocity(p: &crate::player::Player) -> Vec2 {
    let base = if p.dash_active {
        p.dash_vel
    } else if let Some(c) = &p.control {
        c.vel
    } else {
        p.cur_vel
    };
    // 098c 总速度 `Q`：冲刺/强制位移/自走 + 击退分量 + 场效应。
    base + p.kb_vel + p.pull
}

/// 098c UB: 18 units per 0.03 s, halved for each 20 units/tick of current speed.
fn phoenix_turn_impulse(velocity: Vec2) -> Fix64 {
    // At 28,000 units/s the result is below one Q32.32 bit. Bounding each
    // component here also keeps the squared length representable.
    let limit = Fix64::from_num(28_000);
    let speed = Vec2::new(velocity.x.clamp(-limit, limit), velocity.y.clamp(-limit, limit)).length();
    let exponent = speed * 3 / 2000;
    let whole = exponent.to_num::<u32>();
    if whole >= 42 {
        return Fix64::ZERO;
    }
    // Approximate exp(-t) on [0, ln(2)/4] with its fifth-degree Taylor
    // polynomial, then square twice to recover 2^(-fraction).
    let t = (exponent - Fix64::from_num(whole)) * Fix64::from_num(fixed::consts::LN_2) / 4;
    let tail = (2_i64..=5).rev().fold(Fix64::ONE, |term, order| Fix64::ONE - t * term / order);
    let quarter = Fix64::ONE - t * tail;
    let half = quarter * quarter;
    // The polynomial slightly underestimates the endpoint. Keep the two
    // adjacent exponent intervals monotone where the integer shift changes.
    let fraction_factor = (half * half).max(Fix64::ONE / 2);
    let impulse = Fix64::from_num(600) * fraction_factor;
    Fix64::from_bits(impulse.to_bits() >> whole)
}

impl ProjectileKind {
    /// 该弹体是否参与「撞柱子（静态圆形障碍）」判定，以及判定时用的半径。
    ///
    /// 返回 `None` = 不参与：都是**不飞行**的类型——
    /// `Rock` 是落在目标点的延时爆炸物（不移动）、`Decoy` 是假身、
    /// `Tether` 绑定在目标玩家身上、`Star` 是静态区域、`BindLine` 是两点收拢的线。
    /// 前三者要做阻挡得改成"截断长度/改落点"，是另一类改动，本次不做。
    fn obstacle_radius(&self) -> Option<Fix64> {
        Some(match self {
            ProjectileKind::Bullet { radius, .. }
            | ProjectileKind::Missile { radius, .. }
            | ProjectileKind::Banana { radius, .. }
            | ProjectileKind::Rolling { radius, .. }
            | ProjectileKind::BonusBomb { radius, .. }
            | ProjectileKind::Returner { radius, .. }
            // Gravity 是**场**（引力·暗物质）：与 Star 一样不与柱/障碍碰撞。
            // 旧 bug：它被当成实体弹且半径 600（==拉拽半径），出生点附近任何柱子都会让它**第一帧就被撞销毁**，
            // 表现为“施放了但什么都看不到”。
            | ProjectileKind::PushBullet { radius, .. }
            // 回旋镖单独处理：撞柱是**反弹**而不是消失（原版 BoomerangScript 的 MirrorBy），保留原手感。
            | ProjectileKind::Boomerang { radius, .. } => *radius,
            // 098b 弹体：是否与障碍碰撞由逐弹掩码 `col_mask`（098c `Av[+3]`）决定；
            // 未置位 → 直接穿过柱子（如 S009 父弹/A 父弹）。
            | ProjectileKind::W098b { radius, col_mask, .. } => {
                if *col_mask & W098B_COL_OBSTACLE != 0 {
                    *radius
                } else {
                    return None;
                }
            }
            ProjectileKind::Chain { .. } | ProjectileKind::ScatterLine { .. } => {
                Fix64::from_num(PROJ_HIT_RADIUS_FALLBACK)
            }
            // S018A 暗物质（098c `Jc`：`Av[+3]=true` + `xv=1`）：`Jc` **未设 `Rv`**（`rO` 默认 0）
            // → 与柱的脚本碰撞阈值为 `0 + Rv[柱]`，即**中心进入柱圆即反射**。故此处返 0（非 None）。
            | ProjectileKind::Gravity { .. } => Fix64::ZERO,
            ProjectileKind::Rock { .. }
            | ProjectileKind::Decoy { .. }
            | ProjectileKind::Tether { .. }
            | ProjectileKind::Star { .. }
            | ProjectileKind::BindLine { .. }
            | ProjectileKind::Clone { .. }
            | ProjectileKind::DelayedBlast { .. } => return None,
        })
    }

    fn is_twin(&self) -> bool {
        matches!(self, ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::TwinSilence, .. })
    }

    fn twin_pair_id(&self) -> Option<u32> {
        match self {
            ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::TwinSilence, target, .. } => *target,
            _ => None,
        }
    }

    fn missile_radius(&self) -> Fix64 {
        // TwinSilence has a physical missile radius even though it passes through pillars.
        if let ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::TwinSilence, radius, .. } = self {
            *radius
        } else {
            self.obstacle_radius().unwrap_or(Fix64::ZERO)
        }
    }

    /// 098c「弹体互撞」的类别与旗标（简化版）。
    ///
    /// 实证：098c 每个弹体带类别 `nv` 与 `Av[3p+1..3]` 互撞旗标；相撞时两边各跑自己的处理器
    /// （火球 `ib`：对被撞弹体结算伤害并自毁 `IA(nr)`；回旋镖 `Ub` 只开 1/3 类 → 与同类不互撞）。
    /// 098c 弹体有 HP、我们无，故简化为**相撞互毁**（岩浆另有「吸收」路径，不在此列）。
    /// 返回 `(class, 可互撞的 class 位掩码)`；`None` = 不参与弹体互撞。
    fn missile_collision(&self) -> Option<(u8, u8)> {
        const C1: u8 = 1 << 0; // 弹（直射/追踪/弹跳/散射）
        const C2: u8 = 1 << 1; // 回旋镖
        const C3: u8 = 1 << 2; // 场/块（岩浆等）
        match self {
            ProjectileKind::W098b { proj, col_mask, .. } => {
                if *col_mask & W098B_COL_MISSILE == 0 {
                    return None;
                }
                match proj {
                // 098c `Ub`（11481）只设 `Av[Nb*3+1]=true`（类 1 = 术士）与 `Av[Nb*3+3]=true`（类 3 = 障碍/柱子），
                // **没有** `Av[Nb*3+2]`（类 2 = 弹体）→ 回旋镖**从不与其他弹体互撞**。
                // （注意：098c 的 1/3 类分别是「术士/障碍」，与本模拟的 C1/C3（弹/场）不是同一套编号：
                //   术士命中走 `Sb`、障碍命中走撞柱分支，所以这里的“弹体互撞”类别应为空。）
                    crate::skill::W098bProjKind::Boomerang => Some((2, 0)),
                    crate::skill::W098bProjKind::Magma => None, // 岩浆走 magma_absorb
                    _ => Some((1, C1 | C2 | C3)),
                }
            }
            ProjectileKind::Bullet { .. }
            | ProjectileKind::Missile { .. }
            | ProjectileKind::PushBullet { .. }
            | ProjectileKind::BonusBomb { .. } => Some((1, C1 | C2 | C3)),
            _ => None,
        }
    }
}

/// 098c pB/LB takes precedence over the struck missile's collision callback.
fn try_carry_missile(
    players: &mut [Player],
    projectiles: &mut [Projectile],
    carrier: usize,
    target: usize,
) -> bool {
    let ProjectileKind::W098b {
        on_hit: crate::skill::W098bOnHit::CarrySelf, target: caster, ..
    } = projectiles[carrier].kind else {
        return false;
    };
    let caster = caster.unwrap_or(projectiles[carrier].owner) as usize;
    if let Some(caster) = players.get_mut(caster).filter(|p| p.alive) {
        std::mem::swap(&mut caster.pos, &mut projectiles[target].pos);
        caster.move_target = None;
    }
    projectiles[carrier].alive = false;
    true
}

/// End one cast's twins. Older snapshots may contain an unpaired endpoint.
fn finish_twins(projectiles: &mut [Projectile], index: usize) -> Option<(u32, Vec2, Vec2)> {
    let endpoint = projectiles[index];
    if !endpoint.alive {
        return None;
    }
    projectiles[index].alive = false;
    let pair_id = endpoint.kind.twin_pair_id()?;
    let partner = projectiles.iter_mut().find(|p| {
        p.alive && p.owner == endpoint.owner && p.kind.twin_pair_id() == Some(pair_id)
    })?;
    partner.alive = false;
    Some((endpoint.owner, endpoint.pos, partner.pos))
}

/// S004 回旋镖的飞行阶段（098c：`Ub` 出程 → `ub` 回程弧 → `sb`/`Tb` 飞回施法者）。
///
/// 098c 实码：
/// - 出程（`Out`）：前向匀减速（`yb=-wb²/(2cO)`）+ 侧向匀加速（`Yb=2yb·Wb/wb`，左右交替），时长 `ev`；
/// - 回程弧（`Return`）：`ev` 到期时评估 `Gv=ub` → **镜像加速度**（`U=Y,w=z`）、时长 `gv=ev-0.15s`；
/// - 飞回（`Home`）：`gv` 到期时评估 `Gv=sb`→`jv=Tb`：速度/加速度清零，之后**以 1000/s 追施法者**
///   （转向加速度 1000/s²），**距施法者 <75 即销毁**；施法者已死 → 再飞 1.5s 消失。
///
/// 命中敌人（`Sb`）会直接跳到 `Home`（`call sb()`），且**不再造成伤害**。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BoomerangPhase {
    Out,
    Return,
    Home,
}

/// S014 汲取的移速转移量（098c `Kr=70`，行 257；`hR/gR` 读写的是**移速**）。
const SPEED_DRAIN: f64 = 70.0;
/// S014 重定向后的飞行速度（098c `set Q[nr]=TX*600*.03` = 600/s）。
const REEAIM_SPEED: f64 = 600.0;
/// S014-B 命中友军后重定向的新寿命（098c `ev=(1+.1×ei)`；ei=0 时 = 1.0s）。
const REEAIM_LIFE: f64 = 1.0;
/// S014 回血球抵达判定半径（098c `ZB`：`if Rr<64`）。
const ORB_ARRIVE_RADIUS: f64 = 64.0;
/// S014 回血球飞行速度（098c `ZB`：每 tick 20 单位 → 667/s）。
const ORB_SPEED: f64 = 20.0 / 0.03;

/// 静态圆形障碍（原版 demo 里实际用作"墙/柱子"的碰撞体）。
/// 用圆盘描述，几何与玩家一致，但不参与名次/击杀/死亡判定。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obstacle {
    /// 稳定 id（每轮布局按 0..n-1 顺序赋值）。
    /// 链锚点用它引用柱子：`remove` 不影响其他 id，S013A 换位只改 `pos`、id 不变（链随柱走）。
    pub id: u32,
    pub pos: Vec2,
    pub radius: Fix64,
    /// 柱子 HP（098c nx=40；被弹体伤害摧毁，每轮重生成时恢复）。
    pub hp: u32,
}

impl Obstacle {
    pub fn new(pos: Vec2, radius: f64) -> Self {
        Obstacle {
            id: 0,
            pos,
            radius: Fix64::from_num(radius),
            hp: 40, // 098c nx=40
        }
    }
}

/// 纯表现用战斗事件（**不进快照、不进 `state_hash`**）。
///
/// 由**确定性模拟**产生（各端同样推演，各自得到相同事件），但表现层**不依赖**这个一致性：
/// 客户端只把它当作「本 tick 发生过什么」的日志，用于播报/飘字，**绝不回写模拟状态**。
/// 对应 098c 的自定义音效/漂字事件（见 `AUDIO_PLAN.md` §1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CombatEvent {
    /// Transient replay diagnostics, emitted only by combat-trace builds.
    Trace { kind: &'static str, source: Option<u32>, subject: u32, hp_after: Option<Fix64> },
    /// 一次 AoE 命中 ≥ 3 个敌人（098c `n>=3`）：`vampire` = 施法者戴死亡面具（`scourge_double`）。
    MultiHit { owner: u32, pos: Vec2, vampire: bool },
    /// 岩浆滚石把敌人拍扁（098c `Pancake`）。
    Pancake { victim: u32, pos: Vec2 },
    /// 一次沉默 ≥ 3 个目标（098c `Silencer`）。
    Silencer { owner: u32, pos: Vec2 },
    /// 天罚命中「被链接 + 特殊状态」的目标 → 断链（098c `Denied`/`aR`）。
    Denied { owner: u32, pos: Vec2 },
    /// 燃烧冲刺（S012 A，`Hr`）撞到队友 → 熄灭（098c `lb`「Burn out」）。
    Burnout { owner: u32, pos: Vec2 },
    /// 柱子被摧毁（HP 归零移除）：纯表现，客户端播放碎裂粒子。
    PillarBreak { pos: Vec2 },
    /// AoE 爆炸（新星/陨石/弹体爆炸）：纯表现，客户端播放扩散圆环。
    Explode { pos: Vec2, radius: Fix64 },
    /// 接触 AoE（098c `bA`/`SI`：冲锋/燃烧撞人）：纯表现，客户端画一圈。
    Splash { pos: Vec2, radius: Fix64 },
    /// 治疗脉冲（098c 虔诚：队友回血范围）：纯表现，客户端画绿圈。
    HealPulse { pos: Vec2, radius: Fix64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeathmatchDeath {
    pub victim: u32,
    /// The killer and whether they were alive when the victim died.
    pub killer: Option<(u32, bool)>,
}

/// 确定性对局核心。
#[derive(Clone, Debug)]
pub struct World {
    pub players: Vec<Player>,
    pub arena_radius: Fix64,
    /// 基础生命恢复（HP/s）。098c 里它是主机可调常量
    /// （`-C9` → `In`，默认 `In=.05` / 0.1s tick = **0.5/s`）；这里做成可覆写字段，
    /// 便于测试隔离与以后接入房间设置（默认 = [`crate::balance::Balance::default`]）。
    pub base_regen: f64,
    /// 收缩**开局延迟**（秒，基准值；实际 = 本值 × √存活人数）。098c 设置 6 `wo`。
    pub shrink_delay_secs: Fix64,
    /// 收缩**总时长**（秒；满员从开始收缩到 0）。**连续收缩，非按环**；
    /// 实际总时长 = 本值 × √(存活/初始)，速率由「参考半径 / 实际总时长」反推。
    pub shrink_total_secs: Fix64,
    /// 本轮参考半径（开局/重设时的场地半径）：用于按“总时长”反推收缩速率。
    pub shrink_ref_radius: Fix64,
    /// 全局伤害倍率（098c 设置 2 `Gn`，默认 1.0）：所有技能/接触伤害乘它。
    pub damage_mult: Fix64,
    /// 全局击退倍率（098c 设置 3 `Hn`，默认 1.0）：KI/接触踢击的击退冲量乘它。
    pub knockback_mult: Fix64,
    /// 出界（岩浆）伤害倍率（098c 设置 1 `To`，默认 1.0 = 标准 9/s；`0` = 关闭岩浆）。
    pub lava_damage_mult: Fix64,
    /// 柱子模式（**我们自己的设置**）：0=关闭 1=随机（0~5 根，可无）2=每局必有（1~5 根）。
    pub pillar_mode: u8,
    /// 冰面模式（**我们自己的设置**）：0=关闭 1=随机（50% 有）2=每局必有。
    pub ice_mode: u8,
    /// 试验场模式（单机技能试验场）：不缩圈、不出圈掉血、不判对局结束。
    pub sandbox: bool,
    /// 柱子/障碍布局使用的确定性种子。每轮递增，保证各小局地形不同、且两端一致。
    pub round_seed: u64,
    /// 场景里的静态圆形障碍（柱子/墙）
    pub obstacles: Vec<Obstacle>,
    /// 场上飞行物 / 延时区域
    pub projectiles: Vec<Projectile>,
    /// 当前轮数（098c 岩浆成长用；调用方每轮开始时设置，快照同步）。
    pub round_number: u32,
    /// 本局伤害矩阵：`damage_matrix[攻][受]` = 累计伤害（助攻/最高伤害统计用，D6）；
    /// 随 `reset_round` 清空、随快照同步。
    pub damage_matrix: Vec<Vec<Fix64>>,
    /// 化身模式的**累计伤害积分**（098c `JV`：`fI` 里 `JV[i] += Rn[i]`，跨轮累加；
    /// 化身**被杀死**时其 `JV[化身]=0`，使其「当过就重新排队」）。每次加冕取最大者。
    pub avatar_score: Vec<Fix64>,
    /// 按死亡先后记录的玩家 id（用于本局名次结算）
    pub(crate) eliminated_order: Vec<u32>,
    /// 本局内发生的击杀：(击杀者 id, 被击杀者 id)
    pub(crate) kills_this_round: Vec<(u32, u32)>,
    /// Ordered deaths awaiting the match's score update, including environmental deaths.
    pub(crate) deathmatch_deaths: Vec<DeathmatchDeath>,
    pub(crate) time: Fix64,
    /// 瞬态渲染痕迹（仅客户端读取，不参与确定性逻辑/序列化）：闪电射线 (起点, 终点, 剩余显示秒)。
    /// 每帧 `step` 开头递减剩余时间、归零清空；由 `execute_effects` 的 Lightning 效果设置（Unity 原版约 0.1s），供 client 画线。
    /// 闪电视觉段列表，每段独立倒计时。
    pub lightning_visual: Vec<(Vec2, Vec2, Fix64)>,
    /// 游戏模式（098c nn，B3）：1=round 默认 / 2=deathmatch / 3=avatar / 4=king / 5=lms。
    pub mode: u8,
    /// 化身玩家 id（模式 3；每轮由调用方设置）。
    pub avatar: Option<u32>,
    /// 国王玩家 id 列表（模式 4；弑王 Doom 用）。
    pub kings: Vec<u32>,
    /// F 槽施法替换（模式 3/4：化身→灾变 S020、国王→虔诚 S021；按玩家索引）。
    pub f_override: Vec<Option<SkillId>>,
    /// 强制回合结束（模式 3 化身被杀即结算）。
    pub round_forced: bool,
    /// 下一轮角色（reset_round 开头从上轮矩阵/rng 掷出，结尾应用）。
    pub(crate) pending_avatar: Option<u32>,
    pub(crate) pending_kings: Vec<u32>,
    /// 缩圈倒计时（098c EA：每 wo×√存活 秒烧掉一环，B5）。
    /// 用 `Fix64`（非 f64）保证跨端确定性；**随快照同步**——曾因漏序列化导致双机缩圈分叉。
    pub(crate) shrink_timer: Fix64,
    /// 冰面区域（U4 圆圈化：中心+半径的圆列表，可重叠拼形；空=本轮无冰面）。
    /// 冰面不被岩浆侵蚀。
    pub ice: Vec<(Vec2, Fix64)>,
    /// 纯表现用战斗事件（见 [`CombatEvent`]）：每 `step` 开头清空、结算点写入；
    /// **不序列化、不进 `state_hash`**。仅在 push 后到下次 `step` 前有效。
    pub combat_events: Vec<CombatEvent>,
}

/// `explode_at` 的伤害距离衰减方式（098c 实证）。
#[derive(Copy, Clone, Debug)]
enum DmgFalloff {
    None,
    /// 乘法：`dmg × (1 - d/k)`（陨石 `oB` 的 `Zb`）。
    Mul(Fix64),
    /// 加法：`dmg - d/k`（灾变 `qC`）。
    Sub(Fix64),
    /// 098c `pI`/`tI` 的衰减：`dmg × (floor + (1-floor)×(1 - d/radius))`（半径由 `explode_at` 传入）。
    FloorMul(Fix64),
}

/// `explode_at` 的**击退**距离衰减方式（098c `mI(HI,JR,HX,lI)` 里的 `lI`）。
/// 关键：`mI` 本身**不含距离项**，击退只乘传入的 `lI`——
/// 只有 S001/S021 把 `lI = 1 - d/1000` 传进来；其余技能 `lI` 是固定系数。
#[derive(Copy, Clone, Debug)]
enum KbAttn {
    /// 旧近似 `(1 - d/radius).max(0.2)`：仅非名册（石头/导弹）保留。
    Radius,
    /// 固定系数（`lI` 与距离无关）。
    Fixed,
    /// `lI = 1 - d/k`（S001 天罚 / S021 虔诚：`mI(ii,gX,cX,1-cO/$3E8)`）。
    Mul(Fix64),
}

/// 098c 天罚系（S001/S020/S021）的「Denied 断链」模式（`mC`/`qC`/`QC`）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DeniedMode {
    /// 非天罚系：不做 Denied。
    Off,
    /// S001/S021（`mC`/`QC`）：仅当被链接的敌人处于特殊状态（危险地形/风步/凤凰态）才断。
    Conditional,
    /// S020（`qC`）：**无条件**断被链接敌人的链。
    Unconditional,
}

impl World {
    /// 创建一场对局。`player_count` 为玩家人数；`seed` 用于 AI / 初始布局等确定性随机。
    pub fn new(player_count: u32, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let arena_radius = Fix64::from_num(Balance::start_radius_for(player_count));
        let mut players = Vec::with_capacity(player_count as usize);
        // 把玩家在 arena*0.6 的环上**均匀等分**分布（并整体随机旋转一帧视角），
        // 保证彼此初始不重叠且出界伤害不至于一开始就触发。
        let spawn_rot = Fix64::from_num(std::f64::consts::TAU) * rng.next_fix();
        for id in 0..player_count {
            let r = arena_radius * Fix64::from_num(0.6);
            let angle = spawn_rot
                + Fix64::from_num(std::f64::consts::TAU) * Fix64::from_num(id as f64 / player_count as f64);
            let pos = Vec2::new(r * crate::fix::cos(angle), r * crate::fix::sin(angle));
            players.push(Player::new(id, pos, Fix64::from_num(crate::player::DEFAULT_RADIUS)));
        }
        let mut obstacles = Vec::new();
        _layout_obstacles(&mut obstacles, &mut rng, arena_radius, 1);
        World {
            players,
            arena_radius,
            base_regen: crate::balance::Balance::default().hp_regen,
            shrink_delay_secs: Fix64::from_num(crate::balance::Balance::default().shrink_delay_secs),
            shrink_total_secs: Fix64::from_num(DEFAULT_SHRINK_TOTAL_SECS),
            shrink_ref_radius: arena_radius,
            damage_mult: Fix64::ONE,
            knockback_mult: Fix64::ONE,
            lava_damage_mult: Fix64::ONE,
            pillar_mode: 1,
            ice_mode: 1,
            sandbox: false,
            round_seed: seed,
            obstacles,
            projectiles: Vec::new(),
            eliminated_order: Vec::new(),
            kills_this_round: Vec::new(),
            deathmatch_deaths: Vec::new(),
            round_number: 1,
            damage_matrix: vec![vec![Fix64::ZERO; player_count as usize]; player_count as usize],
            avatar_score: vec![Fix64::ZERO; player_count as usize],
            time: Fix64::ZERO,
            lightning_visual: Vec::new(),
            mode: 1,
            avatar: None,
            kings: Vec::new(),
            f_override: vec![None; player_count as usize],
            round_forced: false,
            pending_avatar: None,
            pending_kings: Vec::new(),
            shrink_timer: Fix64::from_num(
                Balance::default().shrink_delay_secs * (player_count.max(1) as f64).sqrt(),
            ),
            ice: Vec::new(),
            combat_events: Vec::new(),
        }
    }

    pub fn time(&self) -> Fix64 {
        self.time
    }

    /// 给定所有玩家的输入，推进固定步长。
    pub fn step(&mut self, input: InputSlice, dt: Fix64) {
        debug_assert_eq!(input.len(), self.players.len(), "input 必须覆盖每位玩家");
        self.time += dt;
        // 瞬态渲染痕迹：每帧递减剩余显示时间，归零后清空（由本帧施放的闪电效果重新设置并计时）。
        // 纯表现事件每 tick 重建（见 `CombatEvent`）；不参与确定性/快照。
        self.combat_events.clear();
        let mut expire = false;
        for (_, _, rem) in self.lightning_visual.iter_mut() {
            *rem -= dt;
            if *rem <= Fix64::ZERO {
                expire = true;
            }
        }
        if expire {
            self.lightning_visual.retain(|(_, _, rem)| *rem > Fix64::ZERO);
        }

        // 0) 先应用明确的停止、移动和清队指令。
        for (p, pi) in self.players.iter_mut().zip(input.iter()) {
            if !p.alive {
                continue;
            }
            if pi.clear_queue {
                p.cmd_clear();
            }
            if pi.stop_move {
                p.move_target = None;
            }
            // The right-click edge survives lockstep buffering. A held target alone
            // is not a new order, even if it arrives after the rewind frame.
            let direct_move = pi.phoenix_order && pi.set_target.is_some();
            if (pi.stop_move || direct_move)
                && matches!(p.caster.phase(), crate::skill::CastPhase::Windup { .. })
            {
                p.caster.interrupt();
            }
            if direct_move {
                p.awaiting_move_order_after_rewind = false;
            }
        }

        // 1) 技能：处理施法输入 → 推进施法状态机 → 结算完成的效果
        for p in &mut self.players {
            p.phoenix_marks.retain(|mark| mark.expires_at > self.time);
        }
        let just_cast = self.handle_casts(&input, dt);

        // 2) 应用移动输入（跳过本帧刚进入施法的玩家：施法取消旧移动命令）
        let mut phoenix_shots: Vec<(u32, Vec2, Vec2)> = Vec::new(); // (owner, 位置, 方向) 凤凰弹（B4-R）
        let mut fake_locs: Vec<(u32, Vec2)> = Vec::new();
        for (i, (p, pi)) in self.players.iter_mut().zip(input.iter()).enumerate() {
            if !p.alive || just_cast[i] {
                continue;
            }
            let target = if p.awaiting_move_order_after_rewind { None } else { pi.set_target };
            // C4 幻象：若处于「待幻」且收到移动目标 → 触发留假身+瞬移（不真正移动）。
            // 只有给出移动目标才触发；无目标时不取消（由 tick_buffs 的超时窗口回收）。
            if p.fake_active.is_some() {
                if let Some(target) = target {
                    fake_locs.push((i as u32, target));
                }
                continue;
            }
            // R2b 冲刺斩：给新的移动目标 → 解除冲刺并现身（原版 `IdoDSWL`）。
            // B4-R 凤凰态（098c `WB`/`UB`）：
            //   - 普通移动指令 → `bO(gX, 18×0.5^(v/20))` **转向冲刺**（v 为每 tick 速度，单位/帧）；
            //   - 疾风步状态中（`Fr[gX]`）→ 额外发射凤凰弹（`tB`，速度 1000、半径 44）。
            if let Some(t) = target.filter(|_| pi.phoenix_order && p.phoenix_remaining > Fix64::ZERO) {
                let d = t - p.pos;
                if d.length() > Fix64::ZERO {
                    let nd = d.normalized();
                    p.move_target = Some(t);
                    if p.windwalk_state > Fix64::ZERO && !p.charging {
                        phoenix_shots.push((i as u32, p.pos, nd));
                        // 098c UB 发弹后执行 AA/PB，取消风步和凤凰的剩余时间。
                        p.end_windwalk();
                        p.phoenix_remaining = Fix64::ZERO;
                    } else {
                        let impulse = phoenix_turn_impulse(player_velocity(p));
                        p.cur_vel += nd * impulse;
                    }
                }
                continue;
            }
            if target.is_some() && p.dash_active {
                p.dash_active = false;
                p.dash_vel = Vec2::ZERO;
                p.control = None; // 若有残留强制态也一并清除
                p.remove_buff(BuffKind::Stealth);
            }
            // 仅在有新移动目标时更新 move_target；None 表示“本帧没有新目标”，不覆盖（让 shift 队列的移动得以保留）。
            // **施法中不接受新的移动目标**（098c：施法锁定走位）。
            // 客户端的移动目标是**持续电平量**（每帧重发，防帧同步输入缓存丢指令），
            // 且它只在「观察到 busy」那一帧才清自己的 `player_target` —— 网络下有 RTT，
            // 所以 host 侧必须自己丢掉施法期间到达的旧目标，否则角色会一边施法一边继续走。
            if let Some(t) = target {
                if !p.caster.is_busy() {
                    p.move_target = Some(t);
                }
            }
        }
        for (pid, target) in fake_locs {
            self.fake_locate(pid, target);
        }

        // 3) 移动：本帧流程 = 清 pull → 场效应累加 pull → 合成速度推进 + buff 计时
        let mut new_deaths = Vec::new();
        // 本 tick 完成回溯的玩家（用于延迟清除指向他们的链 Tether，避开 borrow）。
        let mut rewind_done: Vec<u32> = Vec::new();
        for p in self.players.iter_mut() {
            p.reset_pull();
        }
        // 3b) 场效应贡献本帧附加速度（引力场 / 回拉线等；暂为空，各技能接入）
        self.step_area_forces(dt);
        // 3c) T2 扇扫连射：按心率依次发射
        self.step_sweep(dt);
        let ice_flags: Vec<bool> = self.players.iter().map(|p| self.on_ice(p.pos)).collect();
        let mut player_motion = Vec::with_capacity(self.players.len());
        for (p, flag) in self.players.iter_mut().zip(ice_flags) {
            p.on_ice = flag;
            let start = p.pos;
            p.step_velocity(dt);
            let end = p.pos;
            let had_shadow_anchor = p.shadow_anchor.is_some();
            p.tick_buffs(dt);
            let mut teleported = had_shadow_anchor && p.shadow_anchor.is_none();
            // 熔岩靴激活 CD 递减（098b 25s，D8/M5）。
            if p.lava_boot_cd > Fix64::ZERO {
                p.lava_boot_cd = (p.lava_boot_cd - dt).max(Fix64::ZERO);
            }
            // 098c `Fr[unit]`: S010 A 冲锋 / B 隐身共享时限。
            p.tick_windwalk(dt);
            // 凤凰态倒计时（B4-R）：到期解除冲刺。
            if p.phoenix_remaining > Fix64::ZERO {
                p.phoenix_remaining = (p.phoenix_remaining - dt).max(Fix64::ZERO);
                if p.phoenix_remaining == Fix64::ZERO && p.dash_active {
                    p.dash_active = false;
                    p.dash_vel = Vec2::ZERO;
                    p.control = None;
                }
            }
            // 基础生命恢复（098c `In[]`：地图自维护、0.1s 定时器回血；基础 **0.5/s**）
            // + 物品回复（斗篷/坠饰等）。化身另有角色倍率 `In *= (1+n/2)`（`role_regen_mult`）。
            // 注：098c 的精通只经 `Hn` 影响击退（kf L12917），无精通→回血链路。
            if p.alive && !p.healing_blocked() {
                let regen = ((self.base_regen
                    + p.item_fx.regen_add
                    - p.item_fx.regen_penalty)
                    .max(0.0))
                    * p.role_regen_mult;
                p.hp = (p.hp + Fix64::from_num(regen) * dt).min(p.max_hp);
            }
            // Doom（098c 国王模式：弑王者所在队伍 −10 HP/s，持续 50s）；可致死亡。
            if p.doom > 0.0 {
                if p.alive {
                    p.hp = (p.hp - Fix64::from_num(p.doom) * dt).max(Fix64::ZERO);
                    if p.hp == Fix64::ZERO {
                        p.alive = false;
                        new_deaths.push(p.id);
                    }
                }
                // 098c `LO(function II, 50, ...)` → 50 s 后 `In += 1`（解除）。
                p.doom_remaining = (p.doom_remaining - dt).max(Fix64::ZERO);
                if p.doom_remaining == Fix64::ZERO {
                    p.doom = 0.0;
                }
            }
            // S006 时光回溯（098c `RR` 2609）：到点闪回锚点，恢复**位置/HP/动量(Q/S)/硬体(Hr)**，
            // 张力 `mana` 削到 `快照 + keep×(当前-快照)`（`gn=ee+(.8-.1zr)(gn-ee)`），
            // 并「Dispels link and negative buffs」（断链由循环后处理，减益立即清）。
            if let Some(rw) = p.rewind.filter(|_| p.alive) {
                let rem = rw.remaining - dt;
                if rem <= Fix64::ZERO {
                    Self::restore_rewind(p, rw);
                    teleported = true;
                    rewind_done.push(p.id);
                } else {
                    p.rewind = Some(crate::player::Rewind { remaining: rem, ..rw });
                }
            }
            player_motion.push((!teleported).then_some((start, end)));
        }

        // 3b) S006 回溯收尾（098c `RR`）：断自己拥有的链（`aR(ii)`）+ 挣脱**敌方**钩在自己身上的链（`VR(ii,false)`）。
        for id in rewind_done.drain(..) {
            self.clear_rewind_links(id);
        }

        // 4) 场地收缩（随时间）—— 试验场不缩圈
        if !self.sandbox {
            self.shrink_arena(dt);
        }

        // 5) 玩家之间的碰撞
        let collision_events =
            resolve_player_collisions(&mut self.players, dt, self.damage_mult, self.knockback_mult);
        self.combat_events.extend(collision_events);
        // Contact damage is applied directly by the collision solver. Resolve its
        // lethal TimeShifts before later phases consume the pre-teleport motion.
        for (player, motion) in self.players.iter_mut().zip(&mut player_motion) {
            if Self::rewind_from_lethal_hit(player) {
                *motion = None;
                player.contact_by_enemy = None;
                rewind_done.push(player.id);
            }
        }
        for id in rewind_done {
            self.clear_rewind_links(id);
        }
        // 招架（098c `CA`）：在处理完本 tick 伤害后统一判定。
        self.process_parry(dt);
        // 燃烧冲刺熄灭/结束（自然结束或被打断）时清 `burning`。
        for p in self.players.iter_mut() {
            if p.burning && p.control.is_none() && p.kick.is_none() {
                p.end_burning_dash();
            }
        }
        // 5b) 玩家与障碍（圆形柱子）的分离
        self.resolve_obstacles(dt);

        // 6) 飞行物 / 延时区域
        self.step_projectiles(dt, &player_motion);
        // 6b) 暗物质的「拉飞弹」（098c `hc` nv==2 分支）
        self.step_gravity_pull_projectiles(dt);

        // 7) 边界：出界掉血（无自动回收，玩家需自己走位回去）+ 死亡
        let ice_flags: Vec<bool> = self.players.iter().map(|p| self.on_ice(p.pos)).collect();
        let mut lava_credit: Vec<(u32, u32, Fix64)> = Vec::new();
        let mut lava_rewinds = Vec::new();
        let np = self.players.len();
        for (p, on_ice_now) in self.players.iter_mut().zip(ice_flags) {
            if !p.alive {
                continue;
            }
            if !self.sandbox && p.pos.length() > self.arena_radius && !on_ice_now {
                // 球心已出圈：持续掉血。回去靠自己走位。（boost 期间返一半回血）
                // 圈外 = 熔岩：踩上即受 9/s；熔岩靴**被动** `To` 倍率（.96/.94/.92）常驻；
                // **激活窗口**（`kC` 的 `To/=8`，87.5% 抵抗 3/4/5s、CD25s）见 Nova 臂；
                // -0.1 hp/s 惩罚照常生效。
                let shielded = p.has_buff(BuffKind::LavaShield);
                // 熔岩靴：**被动** `To` 倍率（.96/.94/.92）常驻；激活窗口（`kC` 的 `To/=8`）再 ×12.5%。
                let lava_mult = if shielded { 1.0 - p.item_fx.lava_resist_frac } else { 1.0 };
                let lava_mult = lava_mult * p.item_fx.lava_passive_mult * p.lava_taken_mult;
                // 岩浆伤害（098c 解码实证，war3map_pretty.j `nA` 每 0.1s 扣 `To[id]`）：
                // 每跳恒定 `To[id]≈0.9`，显示 `To[0]*$A`（$A=10 跳/秒）→ **约 9/s 恒定**。
                // 全 JASS 无「随回合数成长」的缩放（仅国王模式对君主 ±10% 抗岩浆、物品减速等），
                // MECHANICS.md「To[0] 随回合数成长」是文档误差；「拖延越久越痛」实际来自**缩圈导致暴露更多**，
                // 已由 shrink_arena 实现。故此处不用 round_scale，固定 1.0。
                let round_scale = 1.0;
                let lava_to = Fix64::from_num(OUT_HURT * lava_mult * round_scale)
                    * self.lava_damage_mult
                    * dt;
                let net = p.soak_boost(lava_to);
                p.hp = (p.hp - net).max(Fix64::ZERO);
                #[cfg(feature = "combat-trace")]
                self.combat_events.push(CombatEvent::Trace { kind: "lava_tick", source: None, subject: p.id, hp_after: Some(p.hp) });
                if Self::rewind_from_lethal_hit(p) {
                    lava_rewinds.push(p.id);
                    continue;
                }
                // 098c `nA`：岩浆伤同时 `dX(id,To[id])` → **张力 += 岩浆量**（挨打回魔）。
                p.mana += lava_to.to_num::<f64>();
                // 098c `nA`：岩浆伤把**一半**记到「最后伤害我的人」名下（`Jn[受][An] += To/2`），
                // 用于助攻统计。注意它**不进** `Rn`（本轮伤害），故不影响化身加冕积分 —— 见上面的
                // 伤害结算处累加。这里先收集，循环外统一记账（避免与 players 的借用冲突）。
                if let Some(k) = p.last_hit_by {
                    if k != p.id && (k as usize) < np {
                        lava_credit.push((k, p.id, net / Fix64::from_num(2.0)));
                    }
                }
            }
            if p.hp <= Fix64::ZERO && p.alive {
                p.hp = Fix64::ZERO;
                p.alive = false;
                new_deaths.push(p.id);
            }
        }
        for id in lava_rewinds {
            self.clear_rewind_links(id);
        }
        // 岩浆伤害归属（098c `Jn[受][An] += To/2`）。
        for (attacker, victim, half) in lava_credit.drain(..) {
            if let Some(row) = self.damage_matrix.get_mut(attacker as usize) {
                if let Some(cell) = row.get_mut(victim as usize) {
                    *cell += half;
                }
            }
        }
        // 凤凰弹生成（B4-R）：从角色位置朝点地目标直射。
        for (owner, pos, dir) in phoenix_shots.drain(..) {
            // 098c `tB` 实证：凤凰弹速度 **1000**、半径 **44**、寿命 `1.4×(1+.1ei)`；
            // 098c `sB` 实证：弹体伤害 = `4 + 0.5×Xv`，`Xv = Wr[id]+wr[id]`
            // = 槽 3（S012 本身，即 R 槽）+ 槽 2（S008/S009/S010，即 E 槽）的**等级之和**。
            // 这也是 098c 把凤凰与**疾风步**设计成连携（`UB` 的 `Fr[gX]` 分支）的根据。
            let (ei, lv_r, lv_e) = self.players.get(owner as usize).map(|p| {
                let lv_e = [crate::skill::SkillId::S008, crate::skill::SkillId::S009, crate::skill::SkillId::S010]
                    .iter()
                    .map(|s| p.skill_level(*s))
                    .max()
                    .unwrap_or(0);
                (u32::from(p.mastery[2]), p.skill_level(crate::skill::SkillId::S012), lv_e)
            }).unwrap_or((0, 1, 0));
            let dmg = Fix64::from_num(4) + Fix64::from_num(lv_e + lv_r) / 2;
            let speed = Fix64::from_num(1000.0);
            let life = Fix64::from_num(70 + 7 * ei) / 50;
            self.projectiles.push(Projectile {
                owner,
                kind: ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Straight,
                    vel: dir * speed,
                    speed,
                    radius: Fix64::from_num(44.0),
                    remaining: life,
                    life,
                    gx: dmg,
                    pillar_dmg: dmg,
                    kb_ji: Fix64::ONE,
                    ignite: None,
                    blast: None,
                    target: None,
                    bob_phase: BoomerangPhase::Out,
                    on_hit: crate::skill::W098bOnHit::Phoenix,
                    debuff_dur: Fix64::ZERO,
                    lateral: Fix64::ZERO,
                    forward_dir: dir,
                    out_dist: life * speed,
                    burst: 0,
                    emit_cooldown: Fix64::ZERO,
                    emit_angle: 0.0,
                    pillar_bounce: false,
                    pillar_rest: Fix64::ZERO,
                    lightning_dmg: Fix64::ZERO,
                    weaken_armed: false,
                    blast_dmg: dmg,
                    blast_floor: Fix64::ZERO,
                    blast_on_expiry: false,
                    is_fireball: false,
                    class: ProjClass::ReflectTransfer, // 凤凰弹（`tB` 未设 Ev）
                    direct_dmg: None,
                    chase: None,
                    col_mask: W098B_COL_ALL,
                    s009_role: S009_ROLE_NONE,
                },
                pos,
                alive: true,
            });
        }
        // 岩浆/Doom 死亡也走 record_death（模式钩子：DM 复活 / LMS 救活受害者 / 化身结算）。
        for victim in new_deaths {
            self.record_death(victim);
        }
        // 复活调度（模式 2/5，B3）：到点满血复活。
        self.tick_respawns();

        // 8) shift 指令队列：空闲时逐个执行队头指令（行走完/施法做完再执行下一个）。
        self.step_command_queue();
    }

    /// shift 指令队列：玩家空闲（不施法、无移动目标、不在强制位移/冲刺）时，弹出队头指令执行。
    fn step_command_queue(&mut self) {
        for i in 0..self.players.len() {
            loop {
                if !self.players[i].alive {
                    break;
                }
                // 空闲判定
                let idle = self.players[i].caster.phase() == crate::skill::CastPhase::Idle
                    && self.players[i].move_target.is_none()
                    && self.players[i].control.is_none()
                    && !self.players[i].dash_active;
                if !idle {
                    break;
                }
                let Some(cmd) = self.players[i].cmd_peek() else {
                    break;
                };
                match cmd {
                    Cmd::Move(t) => {
                        self.players[i].cmd_pop();
                        self.players[i].move_target = Some(t);
                        break; // 开始移动：本帧停止级联，等到达后再执行下一个
                    }
                    Cmd::Cast(skill, target) => {
                        let skill = skill.with_role_override(self.f_override.get(i).copied().flatten());
                        let player = &mut self.players[i];
                        player.cmd_pop();
                        if player.tied() || player.silenced() || player.tree_silenced(skill.tree()) {
                            break;
                        }
                        let target = Self::clamp_cast_target(player, skill, target);
                        let def = crate::skill::DefTable::def(skill);
                        let level = player.skill_level(skill);
                        if player.caster.try_cast(&def, level, target, player.pos, player.radius).is_ok() {
                            // 施法开始（会取消移动）；施法状态机由下一帧 handle_casts 推进并结算效果。
                            player.move_target = None;
                            player.end_windwalk_for_cast(skill);
                        }
                        break; // 本帧不再继续执行后续指令（若施成功则进入 busy，若不成功则丢弃）
                    }
                    Cmd::Stop => {
                        self.players[i].cmd_pop();
                        self.players[i].move_target = None;
                        // 停止后继续尝试执行队列里下一个指令
                    }
                }
            }
        }
    }

    /// 施法流程：
    /// 1. 读取本帧的施法请求（若可用则进入前摇）
    /// 2. 推进所有玩家施法状态机（冷却计时 + 前/后摇）
    /// 3. 对前摇结束的技能执行效果
    ///
    /// 返回 `just_cast`：每个玩家本帧是否新开始了一次施法（用于取消旧移动命令）。
    /// 点目标施法：超出该技能最大距离时沿方向压到边界（与客户端指示线同一口径）。
    fn clamp_cast_target(p: &Player, skill: SkillId, target: Option<Vec2>) -> Option<Vec2> {
        let t = target?;
        let max = crate::skill::cast_range_limit(
            skill,
            p.form_of(skill),
            p.skill_level(skill),
            p.mastery[2] as u32,
        );
        match max {
            Some(md) if md > Fix64::ZERO => {
                let d = t - p.pos;
                let len = d.length();
                if len > md {
                    Some(p.pos + d.normalized() * md)
                } else {
                    Some(t)
                }
            }
            _ => Some(t),
        }
    }

    fn handle_casts(&mut self, input: &InputSlice, dt: Fix64) -> Vec<bool> {
        let mut just_cast = vec![false; self.players.len()];
        // F 槽施法替换快照（B3：化身→灾变 S020 / 国王→虔诚 S021），避免借用冲突。
        let f_overrides = self.f_override.clone();
        // S031「Link action」待结算队列 (玩家 id, 是否 Induce)：链激活时可用。
        let mut chain_actions: Vec<(u32, bool)> = Vec::new();

        // a) 先应用新的施法请求（占用本帧的人手）
        for (idx, (p, pi)) in self.players.iter_mut().zip(input.iter()).enumerate() {
            if !p.alive {
                continue;
            }
            // 禁锢（Tied：定身+禁施法）与沉默（B4-Y：禁施法可移动）
            if p.tied() || p.silenced() {
                continue;
            }
            if let Some((skill, target)) = pi.cast {
                // S031「Link action」（098c `Arpm`）：链激活时可用（L1 Release / L2 Induce）。
                // 链激活期间 S019 不可用（098c 隐藏 S019、显示 S031）。只收集，稍后统一结算。
                let chain_beam = self.projectiles.iter().find_map(|pr| match &pr.kind {
                    ProjectileKind::Tether { owner, beam, .. } if *owner == idx as u32 => Some(*beam),
                    _ => None,
                });
                // 链弹**飞行途中**（尚未吸附）：098c `uc`/`Uc` 在**施法瞬间**就隐藏 S019/显示 S031，
                // 故此时 S019 同样不可用；按 Y = S031(L1) Release → `aR` 取消在途链弹（`nv[Nb]==2`→`iO`）。
                let chain_inflight = self.projectiles.iter().any(|pr| {
                    pr.owner == idx as u32
                        && matches!(&pr.kind, ProjectileKind::W098b { on_hit, .. }
                            if matches!(on_hit, crate::skill::W098bOnHit::ChainPull | crate::skill::W098bOnHit::RedChain))
                });
                if skill == SkillId::S031 {
                    match (chain_beam, chain_inflight) {
                        (Some(beam), _) => chain_actions.push((idx as u32, beam)), // 已吸附：Release/Induce
                        (None, true) => chain_actions.push((idx as u32, false)),  // 飞行中：Release（取消链弹）
                        (None, false) => {}                                       // 无链：忽略
                    }
                    continue;
                }
                if skill == SkillId::S019 && (chain_beam.is_some() || chain_inflight) {
                    continue; // 链已存在/在途：忽略（098c S019 不可用）
                }
                // F 槽替换（模式 3/4）：天罚 S001 在化身/国王手里变成灾变/虔诚。
                let skill = skill.with_role_override(f_overrides.get(idx).copied().flatten());
                // 098c `AC` **逐技能槽沉默**：该技能所属树被沉默 → 拒施（与全局 `silenced()`/`tied()` 并行）。
                if p.tree_silenced(skill.tree()) {
                    continue;
                }
                // C3 影身·召回：已有锚点时再按影身 = 立即传回（原版 `BackToShadow` 忽略冷却）
                if skill == SkillId::Shadow && p.shadow_anchor.is_some() {
                    p.apply_phoenix_cast_tension();
                    let anchor = p.shadow_anchor.take().unwrap();
                    p.pos = anchor;
                    p.shadow_window = Fix64::ZERO;
                    p.move_target = None;
                    p.end_windwalk(); // 施放技能 → 提前结束疾风步（098c）
                    just_cast[idx] = true;
                    continue;
                }
                // R1b 二段闪·第二段：窗口内再按 = 免冷却短闪一次（原版 `Skillscd`，距离 4）
                if skill == SkillId::Blink2 && p.blink2_window.is_some() {
                    p.apply_phoenix_cast_tension();
                    p.blink2_window = None;
                    if let Some(t) = target {
                        let d = t - p.pos;
                        let dist = d.length();
                        if dist > Fix64::ZERO {
                            // 短闪距离（旧尺度 4 → war3 尺度 ×60，过渡换算见 PORT_098B_DECISIONS.md D4）
                            let md = Fix64::from_num(4.0 * 60.0);
                            if dist > md {
                                p.pos += d.normalized() * md;
                            } else {
                                p.pos = t;
                            }
                        }
                    }
                    p.move_target = None;
                    p.end_windwalk(); // 施放技能 → 提前结束疾风步（098c）
                    just_cast[idx] = true;
                    continue;
                }
                let def = DefTable::def(skill);
                let target = Self::clamp_cast_target(p, skill, target);
                // 无蓝量系统（PORT_098B_DECISIONS.md D3）：098b 施法不耗蓝，仅冷却/前摇门控。
                if p
                    .caster
                    .try_cast(&def, p.skill_level(skill), target, p.pos, p.radius)
                    .is_ok()
                {
                    // 施法开始：取消当前移动命令（施法优先于走位）
                    p.move_target = None;
                    p.end_windwalk_for_cast(skill);
                    just_cast[idx] = true;
                }
            }
        }

        // S031 结算（`players` 借用已释放）：L2 Induce → 断链定时器 `+3×jn` + 自伤 4 + 1s CD；
        // L1 Release → 断链（098c `aR`）。无链则忽略。
        for (idx, induce) in chain_actions.drain(..) {
            let (jn, cd_ok, alive) = match self.players.get(idx as usize) {
                Some(p) => (p.jn(), p.chain_action_cd <= Fix64::ZERO, p.alive),
                None => continue,
            };
            if !alive || (induce && !cd_ok) {
                continue;
            }
            let mut matched = false;
            for pr in self.projectiles.iter_mut() {
                if let ProjectileKind::Tether { owner, remaining, .. } = &mut pr.kind {
                    if *owner != idx {
                        continue;
                    }
                    if induce {
                        if let Some(rem) = remaining {
                            *rem += Fix64::from_num(3.0 * jn);
                        }
                    } else {
                        pr.alive = false;
                    }
                    matched = true;
                    break;
                }
            }
            // 链弹飞行中：Release 取消它（098c `aR`→`iO`）；Induce 对未吸附的链弹不生效。
            if !matched && !induce {
                for pr in self.projectiles.iter_mut() {
                    if pr.owner == idx
                        && matches!(&pr.kind, ProjectileKind::W098b { on_hit, .. }
                            if matches!(on_hit, crate::skill::W098bOnHit::ChainPull | crate::skill::W098bOnHit::RedChain))
                    {
                        pr.alive = false;
                        matched = true;
                        break;
                    }
                }
            }
            if matched {
                self.players[idx as usize].apply_phoenix_cast_tension();
                if induce {
                    if let Some(p) = self.players.get_mut(idx as usize) {
                        p.chain_action_cd = Fix64::from_num(1.0);
                        // 098c `FX(ii,4)`：自伤 4，保底 0.5（不可自杀）。
                        p.hp = if p.hp <= Fix64::from_num(4.5) {
                            Fix64::from_num(0.5)
                        } else {
                            p.hp - Fix64::from_num(4.0)
                        };
                    }
                }
                just_cast[idx as usize] = true;
            }
        }

        // An accepted direct cast supersedes older queued orders. Shift orders
        // supplied in this frame still join the queue after the direct cast.
        for (idx, (p, pi)) in self.players.iter_mut().zip(input.iter()).enumerate() {
            if !p.alive {
                continue;
            }
            if just_cast[idx] {
                p.cmd_clear();
            }
            for cmd in pi.queued.iter().copied() {
                p.cmd_push(cmd);
            }
        }

        // b) 推进施法状态机；收集本帧“前摇结束”的效果并执行
        let mut fire_queue: Vec<(u32, SkillId, Option<Vec2>)> = Vec::new();
        for (idx, p) in self.players.iter_mut().enumerate() {
            if !p.alive {
                // 死亡即取消在途前摇，避免“尸体施法”（record_death 也会清，双保险）。
                p.caster.interrupt();
                continue;
            }
            if let Some((id, target)) = p.caster.advance(dt) {
                fire_queue.push((idx as u32, id, target));
                let lv = p.skill_level(id);
                let alt = p.form_of(id);
                p.caster.begin_cooldown(id, lv, alt);
            }
        }

        // 执行本帧完成前摇的技能效果
        execute_effects(self, &fire_queue);

                just_cast
    }

    /// 场地收缩（U3 连续化）：保留 098c 的时间节奏——首个间隔 `wo×√存活` 秒后开始，
    /// 之后以 `环宽/(wo×√存活)` 每秒的**连续速率**收缩（人越少越快）。
    /// 总吞没时长与按环步进的 098c 完全一致，只是抹平了 war3 地形格的阶梯感（D13）。
    fn shrink_arena(&mut self, dt: Fix64) {
        let alive = self.players.iter().filter(|p| p.alive).count().max(1) as f64;
        if self.shrink_timer > Fix64::ZERO {
            self.shrink_timer -= dt;
            return;
        }
        // 连续收缩（我方模型）：满员总时长 `shrink_total_secs`；实际总时长 = 本值 × √(存活/初始)。
        // 速率由「本轮参考半径 / 实际总时长」给出（参考半径开局固定 → 线性缩到 0）。
        let alive0 = self.players.len().max(1) as f64;
        let total = self.shrink_total_secs.to_num::<f64>().max(0.01);
        let scale = (alive0 / alive.max(1.0)).sqrt();
        let rate = self.shrink_ref_radius.to_num::<f64>() / total * scale;
        self.arena_radius = (self.arena_radius - Fix64::from_num(rate * dt.to_num::<f64>())).max(Fix64::ZERO);
    }

    /// C4 幻象·第二阶段：本体沿 `target` 方向瞬移 2，原位留 2 个假身（约 120° 间隔），
    /// 假身持续 `fake_window`（待幻剩余时间）秒。
    fn fake_locate(&mut self, pid: u32, target: Vec2) {
        let idx = pid as usize;
        let Some(p) = self.players.get_mut(idx) else { return };
        let center = p.pos;
        let dir = (target - center).normalized();
        let shift = if dir.length_squared() == Fix64::ZERO {
            Vec2::new(Fix64::from_num(2), Fix64::ZERO)
        } else {
            dir * Fix64::from_num(2)
        };
        let lifetime = p.fake_active.take().unwrap_or(Fix64::from_num(2.0));
        let radius = p.radius;
        p.pos = center + shift;
        p.move_target = None;
        // 两个假身：一个在原位，一个在原位 + 旋转 120° 偏移
        let off2 = crate::fix::rotate_ccw(shift, Fix64::from_num(std::f64::consts::TAU / 3.0));
        for off in [shift, off2] {
            self.projectiles.push(Projectile {
                owner: pid,
                kind: ProjectileKind::Decoy { radius, lifetime },
                pos: center + off,
                alive: true,
            });
        }
    }
    ///
    /// 各区域类技能（Y3 引力场、Y1 回拉线）接入时在此累加 `p.pull`。目前为空实现。
    /// 场效应（引力场 / 回拉线）对本帧附加速度的贡献：把要移动的力累加进各玩家 `pull`。
    fn step_area_forces(&mut self, _dt: Fix64) {
        // 引力场（Y3）：把半径内存活敌人吸向场中心
        for pr in self.projectiles.iter() {
            if !pr.alive {
                continue;
            }
            match pr.kind {
                ProjectileKind::Gravity { radius, pull_speed, .. } => {
                    // 098c `hc`：只拉**异队**单位（`cn[Vv[gX]]!=cn[id]`），不含施法者/队友。
                    // 吸力随距离**平方**衰减：`strength = Hc × (1 − d²/R²)`（R=600，`$57E40`），
                    // 超出 R 则为 0（原版不加目标半径）。
                    let owner_team = self.players.get(pr.owner as usize).map(|p| p.team);
                    let r2 = radius * radius;
                    for p in self.players.iter_mut() {
                        if !p.alive || p.id == pr.owner || Some(p.team) == owner_team {
                            continue;
                        }
                        let d = pr.pos - p.pos;
                        let dsq = d.length_squared();
                        if dsq > Fix64::ZERO && dsq < r2 {
                            let falloff = Fix64::ONE - dsq / r2;
                            p.pull += d.normalized() * pull_speed * falloff;
                        }
                    }
                }
                ProjectileKind::Tether { owner, anchor, pull, .. } => {
                    // 链的拉拽（098c `DA` 4294-4323，拉拽 1.4/tick ÷0.03 = 46.7/s）：
                    //   TargetToOwner：拉锚点术士向施法者（蓝链命中术士）
                    //   OwnerToAnchor：拉施法者向锚点（蓝链命中柱子 / 红链命中敌人）
                    //   None：无拉拽（红链命中队友/柱子，只做 YI 切割）
                    const PULL_SPEED: f64 = 1.4 / 0.03;
                    let sp = Fix64::from_num(PULL_SPEED);
                    let anchor_pos = match anchor {
                        TetherAnchor::Player(pid) => {
                            self.players.get(pid as usize).filter(|p| p.alive).map(|p| p.pos)
                        }
                        TetherAnchor::Obstacle(oid) => {
                            self.obstacles.iter().find(|o| o.id == oid).map(|o| o.pos)
                        }
                    };
                    match pull {
                        TetherPull::TargetToOwner => {
                            if let (Some(opos), TetherAnchor::Player(pid)) =
                                (self.players.get(owner as usize).map(|p| p.pos), anchor)
                            {
                                if let Some(t) = self.players.get_mut(pid as usize) {
                                    if t.alive {
                                        let d = opos - t.pos;
                                        if d.length_squared() > Fix64::from_num(1.1) {
                                            t.pull += d.normalized() * sp;
                                        }
                                    }
                                }
                            }
                        }
                        TetherPull::OwnerToAnchor => {
                            if let Some(apos) = anchor_pos {
                                if let Some(o) = self.players.get_mut(owner as usize) {
                                    if o.alive {
                                        let d = apos - o.pos;
                                        if d.length_squared() > Fix64::from_num(1.1) {
                                            o.pull += d.normalized() * sp;
                                        }
                                    }
                                }
                            }
                        }
                        TetherPull::None => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// 098c `hc` 的 `nv==2` 分支：引力·暗物质把附近的**飞弹**也拉向场心。
    /// 每 tick 位移 `1.5×(1−d²/625²)`（源 `$5F5E1`=390625=625²），按 dt 折算到本帧。
    /// 注意：原版对**飞弹不分敌我**都拉（只有 `gX!=nr` 与类型排除），故这里也不过滤 owner。
    fn step_gravity_pull_projectiles(&mut self, dt: Fix64) {
        const MISSILE_PULL_R2: f64 = 390625.0; // $5F5E1 = 625²
        const MISSILE_PULL_FORCE: f64 = 1.5;   // 每 tick（0.03s）位移
        // 先收集场心（不可变借用），再改弹体（可变借用），避免借用冲突。
        let holes: Vec<Vec2> = self
            .projectiles
            .iter()
            .filter(|p| p.alive && matches!(p.kind, ProjectileKind::Gravity { .. }))
            .map(|p| p.pos)
            .collect();
        if holes.is_empty() {
            return;
        }
        let per_frame = Fix64::from_num(MISSILE_PULL_FORCE * dt.to_num::<f64>() / 0.03);
        for pr in self.projectiles.iter_mut() {
            // 不拖场自己；也不拖同类持续场（对齐 098c 排除 `na` 场）。
            // 098c `hc` 还排除 `Ev==8`（S008A 陨石弹）——我方陨石是静态 `DelayedBlast` 落点，一并排除。
            if !pr.alive
                || matches!(
                    pr.kind,
                    ProjectileKind::Gravity { .. }
                        | ProjectileKind::Star { .. }
                        | ProjectileKind::DelayedBlast { .. }
                )
            {
                continue;
            }
            for hpos in &holes {
                let d = *hpos - pr.pos;
                let dsq = d.length_squared().to_num::<f64>();
                if dsq > 0.0 && dsq < MISSILE_PULL_R2 {
                    let falloff = 1.0 - dsq / MISSILE_PULL_R2;
                    pr.pos += d.normalized() * Fix64::from_num(falloff) * per_frame;
                }
            }
        }
    }

    /// T2 扇扫连射：每个带 `sweep` 状态的玩家按心率发射一枚扇形弹，发射完清状态。
    fn step_sweep(&mut self, dt: Fix64) {
        for p in self.players.iter_mut() {
            if !p.alive {
                continue;
            }
            if let Some(s) = &mut p.sweep {
                s.elapsed += dt.to_num::<f64>();
                let cad = s.cadence.max(1e-3);
                while s.elapsed >= cad && s.remaining > 0 {
                    s.elapsed -= cad;
                    self.projectiles.push(Projectile {
                        owner: p.id,
                        kind: ProjectileKind::Bullet {
                            dir: s.dir,
                            speed: s.bullet_speed,
                            damage: s.damage,
                            radius: Fix64::from_num(0.5),
                            remaining: s.range,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                    s.remaining -= 1;
                    s.dir = crate::fix::rotate_ccw(s.dir, Fix64::from_num(s.turn_step));
                }
                if s.remaining == 0 {
                    p.sweep = None;
                }
            }
        }
    }

    /// 柱子锚点解析：按稳定 id 取当前坐标；`None` = 柱子已不存在（被摧毁/未生成）。
    pub fn obstacle_pos_by_id(&self, id: u32) -> Option<Vec2> {
        self.obstacles.iter().find(|o| o.id == id).map(|o| o.pos)
    }

    /// 玩家与圆形障碍的分离：把重叠进柱子的玩家沿圆心连线推出去（纯位置修正，无伤害）。
    fn resolve_obstacles(&mut self, _dt: Fix64) {
        if self.obstacles.is_empty() {
            return;
        }
        for p in self.players.iter_mut() {
            if !p.alive {
                continue;
            }
            let mut hit_wall = false;
            for o in self.obstacles.iter() {
                let delta = p.pos - o.pos;
                let dist_sq = delta.length_squared();
                let min = p.radius + o.radius;
                if dist_sq < min * min {
                    let dist = dist_sq.sqrt();
                    let dir = if dist == Fix64::ZERO {
                        Vec2::new(Fix64::ONE, Fix64::ZERO)
                    } else {
                        delta / dist
                    };
                    let overlap = min - dist;
                    p.pos += dir * overlap;
                    hit_wall = true;
                    // 098c 撞障碍是**逐轴**响应（war3map_pretty.j:8654-8687 对 X/Y 各自 `RA(...)` 检查）：
                    // 英雄 `nv==1` 且 `xv=0.5`（`FR` 创建时设定）→ 走 `set Q=-Q*xv` 分支，
                    // 即该轴速度**反向 ×0.5（半速反弹）**，另一轴保留 → 斜撞沿墙弹开。
                    // （旧实现“接触即 `control = None`”/“逐轴清零”会整体停死，与 098c 不符。）
                    // 098c `WA()`(4671) 的硬体（`Hr`）规则：
                    //   `if not Hr[Vr] then cO=cO*(1+xv) else cO=0` ⇒ **硬体只被推开、不反弹**。
                    // S012 燃烧冲刺（`AB` 6123 `set Hr[ii]=true`，= 我方 `Player.burning`）撞柱时不改速度。
                    if !p.burning {
                        let rest = Fix64::from_num(PLAYER_OBS_RESTITUTION);
                        if let Some(c) = p.control.as_mut() {
                            if c.vel.x * dir.x < Fix64::ZERO {
                                c.vel.x = -c.vel.x * rest;
                            }
                            if c.vel.y * dir.y < Fix64::ZERO {
                                c.vel.y = -c.vel.y * rest;
                            }
                        }
                        // 击退分量同样逐轴半速反弹（098c `Q` 是同一向量）。
                        if p.kb_vel.x * dir.x < Fix64::ZERO {
                            p.kb_vel.x = -p.kb_vel.x * rest;
                        }
                        if p.kb_vel.y * dir.y < Fix64::ZERO {
                            p.kb_vel.y = -p.kb_vel.y * rest;
                        }
                        if p.dash_active {
                            if p.dash_vel.x * dir.x < Fix64::ZERO {
                                p.dash_vel.x = -p.dash_vel.x * rest;
                            }
                            if p.dash_vel.y * dir.y < Fix64::ZERO {
                                p.dash_vel.y = -p.dash_vel.y * rest;
                            }
                        }
                    }
                }
            }
            // E2b 潜行踢·连推：携带 kick 又撞到障碍 → 排一个 0.3s 后的重新踢击（若总窗口还有）。
            if hit_wall && p.ricochet_window > Fix64::ZERO && p.ricochet_kick.is_some() {
                p.ricochet_pending = Some(Fix64::from_num(0.3));
                p.kick = None; // 撞墙即消耗本次踢击，等待重新触发
            }
        }
    }

    /// 对一位玩家施加一笔伤害。有护盾 buff 先吸收，再扣真血；记录击杀来源。
    /// 玩家死亡记账：记录淘汰顺序与击杀者，供 `placement()` / `take_kills()` 用。
    ///
    /// 调用约定：victim 在此前已 `alive = false`。每个玩家只死一次
    /// （`damage_player` 早退 / `explode_at` continue 已保证），故不会重复记账。
    fn record_death(&mut self, victim: u32) {
        self.eliminated_order.push(victim);
        // Cancel actions that still belong to the player. Projectiles already in
        // flight keep their owner and can still hit and score after death.
        let player = &mut self.players[victim as usize];
        player.phoenix_marks.clear();
        // 098c AI -> BR executes the ae-tagged callbacks that restore silenced skills.
        player.silenced_trees.fill(Fix64::ZERO);
        player.caster.interrupt();
        player.rewind = None;
        player.sweep = None;
        player.cmd_clear();
        let killer = player.last_hit_by;
        if self.mode == 2 {
            let killer = killer.map(|id| (id, self.players.get(id as usize).is_some_and(|p| p.alive)));
            self.deathmatch_deaths.push(DeathmatchDeath { victim, killer });
        } else if let Some(k) = killer {
            self.kills_this_round.push((k, victim));
        }
        // 模式化身后处理（098c AI 分支，B3）：
        match self.mode {
            2 => {
                // 当前实现：4 秒后复活。098c JASS 的 so=$A（10 秒），是否对齐需产品决定。
                self.players[victim as usize].respawn_at = Some(self.time + Fix64::from_num(4.0));
            }
            5 => {
                // LMS：凶手死亡 → 其受害者 3 秒后复活（098c so/3）。
                let killer_id = self.players[victim as usize].id;
                for p in self.players.iter_mut() {
                    if !p.alive && p.respawn_at.is_none() && p.last_hit_by == Some(killer_id) {
                        p.respawn_at = Some(self.time + Fix64::from_num(3.0));
                    }
                }
            }
            3 => {
                // 化身被杀 → 立即结算本轮（098c fI）；
                // 同时把化身的**累计伤害积分清零**（`set JV[FV]=0`）→ 下一轮改从其他人里选。
                if self.avatar == Some(victim) {
                    self.round_forced = true;
                    if let Some(score) = self.avatar_score.get_mut(victim as usize) {
                        *score = Fix64::ZERO;
                    }
                }
            }
            4 => {
                // 弑王 Doom（098c `AI` nn==4）：**王所在队伍**的存活成员 `In -= 1` → −10 HP/s，
                // 持续 50 s（`LO(function II, 50, ...)` 后 `In += 1` 解除）。
                // （JASS：`if bn[i] and Nn[i] and cn[NI]==cn[i] then In[i]=In[i]-1.`，NI=死去的王。）
                if self.kings.contains(&victim) {
                    let vteam = self.players[victim as usize].team;
                    for p in self.players.iter_mut() {
                        if p.team == vteam && p.alive && p.id != victim {
                            p.doom = 10.0;
                            p.doom_remaining = Fix64::from_num(50.0);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// 复活到随机出生点（模式 2/5；确定性 rng）。满血、清状态。
    fn revive_player(&mut self, idx: usize) {
        // 确定性复活点：以 round_seed+玩家 id 播种（两端一致）
        let mut rng = Rng::new(self.round_seed ^ (0x9E37_79B9_7F4A_7C15u64.wrapping_mul(idx as u64 + 1)));
        let angle = Fix64::from_num(std::f64::consts::TAU) * rng.next_fix();
        let ring = self.arena_radius * Fix64::from_num(0.5);
        let pos = Vec2::new(ring * crate::fix::cos(angle), ring * crate::fix::sin(angle));
        let id = self.players[idx].id;
        self.eliminated_order.retain(|&victim| victim != id);
        let p = &mut self.players[idx];
        p.alive = true;
        p.hp = p.max_hp;
        p.pos = pos;
        p.move_target = None;
        p.awaiting_move_order_after_rewind = false;
        p.control = None;
        p.pull = Vec2::ZERO;
        p.cur_vel = Vec2::ZERO;
        p.kb_vel = Vec2::ZERO;
        p.kick = None;
        p.dash_active = false;
        p.dash_vel = Vec2::ZERO;
        p.end_burning_dash();
        p.end_windwalk();
        p.phoenix_remaining = Fix64::ZERO;
        p.ricochet_pending = None;
        p.ricochet_kick = None;
        p.ricochet_window = Fix64::ZERO;
        p.rewind = None;
        p.blink2_window = None;
        p.respawn_at = None;
        p.last_hit_by = None;
        p.clear_buffs();
    }

    /// 推进复活调度（模式 2/5）：到点复活。
    fn tick_respawns(&mut self) {
        let now = self.time;
        let due: Vec<usize> = self
            .players
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.alive && matches!(p.respawn_at, Some(t) if t <= now))
            .map(|(i, _)| i)
            .collect();
        for i in due {
            self.revive_player(i);
        }
    }

    /// 离散命中伤害（弹体/爆炸/近战等）：计入 098c `Gn` 伤害成长（命中敌人 ×1.1）。
    fn damage_player(&mut self, id: u32, amount: Fix64, from: Option<u32>) {
        self.damage_player_impl(id, amount, from, true);
    }

    /// 持续伤害（每帧 DoT：引力场/力场/锁链/滚动火球/线束）：同 `damage_player`，
    /// 但**不**涨 `Gn`。原因：098c 的 `Gn×1.1` 由 `bv[弹体]` 门控（每发弹体只触发一次），
    /// 而 DoT 是每帧结算；若每帧都乘 1.1（1.1^60/s）会指数爆炸，几帧内就秒杀满血。
    fn damage_player_dot(&mut self, id: u32, amount: Fix64, from: Option<u32>) {
        self.damage_player_impl(id, amount, from, false);
    }

    fn restore_rewind(player: &mut Player, rewind: crate::player::Rewind) {
        player.pos = rewind.pos;
        player.move_target = None;
        player.awaiting_move_order_after_rewind = true;
        player.hp = player.hp.max(rewind.hp);
        if player.mana > rewind.mana {
            player.mana = rewind.mana + rewind.mana_keep * (player.mana - rewind.mana);
        }
        player.cur_vel = rewind.cur_vel;
        player.kb_vel = rewind.kb_vel;
        player.control = rewind.control;
        player.burning = rewind.burning;
        player.clear_debuffs();
        player.rewind = None;
    }

    /// 098c hI/nA: a lethal hit triggers the active TimeShift before recording a death.
    fn rewind_from_lethal_hit(player: &mut Player) -> bool {
        if !player.alive || player.hp > Fix64::ZERO {
            return false;
        }
        let Some(rewind) = player.rewind.filter(|rewind| rewind.hp > Fix64::ZERO) else {
            return false;
        };
        Self::restore_rewind(player, rewind);
        true
    }

    fn clear_rewind_links(&mut self, player: u32) {
        self.sever_links_owned_by(player);
        self.sever_links_on(player, false);
    }

    /// 伤害结算内核。`grow_gn` = 是否计入 `Gn` 伤害成长（DoT 传 `false`）。
    fn damage_player_impl(&mut self, id: u32, amount: Fix64, from: Option<u32>, grow_gn: bool) {
        // 098c Gn[施法者]（D9 批次1）：伤害成长 × 灼烧惩罚。先取系数再进可变借用。
        let gn = from
            .and_then(|f| self.players.get(f as usize))
            .map(|a| a.gn_factor())
            .unwrap_or(1.0);
        let world_dmg_mult = self.damage_mult;
        // 折算后伤害提出外层：矩阵记账（D6）/回魔（D9）统一用最终值。
        let dealt;
        let (died, rewound) = {
            let p = &mut self.players[id as usize];
            if !p.alive {
                return;
            }
            // 4.6b：按目标护甲×法抗折算 × 098c 攻方 Gn。
            // 守护之盾充能窗口（098c HC）：天罚后 5s 内受伤减免（25%/75%）。
            dealt = if from.is_some() {
                let base = amount * Fix64::from_num(gn * p.dmg_taken_mult) * world_dmg_mult;
                if p.has_buff(BuffKind::Aegis) && p.item_fx.smite_reduction > 0.0 {
                    base * Fix64::from_num(1.0 - p.item_fx.smite_reduction)
                } else {
                    base
                }
            } else {
                amount
            };
            if let Some(hitter) = from {
                p.last_hit_by = Some(hitter);
            }
            // C1 疾跑：boost 期间返还一半伤害回血（soak_boost 返回净扣血）
            let net = p.soak_boost(dealt);
            p.hp = (p.hp - net).max(Fix64::ZERO);
            let rewound = Self::rewind_from_lethal_hit(p);
            let died = p.hp == Fix64::ZERO;
            if died {
                p.alive = false;
            }
            (died, rewound)
        };
        // 098c 挨打回魔（D9 批次1）：目标魔法 += 受到的伤害（击退张力核心）。
        if let Some(p) = self.players.get_mut(id as usize) {
            if p.alive && !rewound {
                p.mana += dealt.to_num::<f64>();
            }
        }
        // 098c 伤害成长（D9 批次1）：**离散命中**敌人时 Gn ×= 1.1（`grow_gn=false` 的 DoT 不算）。
        if grow_gn {
            if let Some(f) = from {
                if let Some(a) = self.players.get_mut(f as usize) {
                    if a.alive {
                        a.on_dealt_damage();
                    }
                }
            }
        }
        // 伤害矩阵记账（D6）：助攻/最高伤害统计的数据源（折算后值）。
        // 按矩阵**实际尺寸**守卫（而非 players.len()）——有些测试/异常路径会手动增减 players
        // 而未同步重建矩阵，旧守卫会越界 panic。
        if let Some(f) = from {
            let fi = f as usize;
            let vi = id as usize;
            if fi < self.damage_matrix.len() && vi < self.damage_matrix[fi].len() {
                self.damage_matrix[fi][vi] += dealt;
            }
        }
        // 化身模式**累计伤害积分**（098c `fI`：`JV[i] += Rn[i]`）。在伤害结算处累加，
        // 与 `Rn`（只计实际造成的伤害、不含岩浆等环境伤害）等价；供下一轮加冕取最大。
        if self.mode == 3 {
            if let Some(f) = from {
                if let Some(score) = self.avatar_score.get_mut(f as usize) {
                    *score += dealt;
                }
            }
        }
        // 死亡面具/鲜血之剑（M3 2c）+ 生命精通 vi（098c kf，B1）：攻方生命偷取与受伤点恢复。
        // vi 每级 +8%（098c L3299 HX×0.08×vi；死亡面具白送的 +3 吸血走 item lifesteal，不加精通级数）。
        // 2026-09-12 修正：098c 的 HX 是**实际造成的伤害**（护甲/法抗/Gn 折算后）→ 用 `dealt` 而非原始 `amount`，
        // 否则对高护甲目标会高估吸血/回血。
        if let Some(f) = from.and_then(|f| self.players.get(f as usize).map(|a| a.id)) {
            // 吸血 = `item_fx.lifesteal`（死亡面具 vi+3 = 24%）+ 生命精通 `vi`（8%/级）。
            // **鲜血之剑的回血是天罚专属**（098c `mC` 的 `DX((Zr+1)*n)`，见 `SkillEffect::W098bNova`），
            // 不走通用伤害路径，故此处不加 `smite_recover`。
            let (lifesteal, vi) = {
                let a = &self.players[f as usize];
                (a.item_fx.lifesteal, a.mastery[0])
            };
            let dealt_f = dealt.to_num::<f64>();
            let vi_steal = dealt_f * 0.08 * vi as f64;
            if lifesteal > 0.0 || vi_steal > 0.0 {
                if let Some(a) = self.players.get_mut(f as usize) {
                    if a.alive {
                        let heal = dealt_f * lifesteal + vi_steal;
                        a.hp = (a.hp + Fix64::from_num(heal)).min(a.max_hp);
                        // 098c `hI`：吸血走 `PX(HI,HX*.08*vi)`，内含 `DX(id,qX/2)`
                        // ⇒ 吸血同时**降自身张力**（治疗副作用，与 `PX` 一致）。
                        a.mana = (a.mana - heal / 2.0).max(0.0);
                    }
                }
            }
        }
        if died {
            self.record_death(id);
        } else if rewound {
            self.clear_rewind_links(id);
        }
    }

    /// 推进飞行物 / 延时区域（倒计时、弹体飞行与命中、爆炸结算、假身生命周期）。
    ///
    /// 所有变更在做完后一次性写入，避免 `projectiles` 与 `players` 的借用冲突。
    fn step_projectiles(&mut self, dt: Fix64, player_motion: &[Option<(Vec2, Vec2)>]) {
        // Tethers in the detached projectile list also need cleanup after a lethal rewind.
        let armed_rewinds: Vec<_> = self.players.iter().filter(|p| p.rewind.is_some()).map(|p| p.id).collect();
        // 本地工作副本（Projectile 是 Copy），在其上推进位移/倒计时并判定命中。
        let mut ps = std::mem::take(&mut self.projectiles);
        let mut fireball_sweeps: Vec<_> = ps.iter().map(|p| {
            let ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Straight,
                is_fireball: true,
                class: ProjClass::ReflectTransfer,
                blast_on_expiry: false,
                remaining,
                ..
            } = p.kind else {
                return None;
            };
            let tick_fraction = if dt > Fix64::ZERO && remaining < dt {
                remaining.max(Fix64::ZERO) / dt
            } else {
                Fix64::ONE
            };
            Some(StraightSweep {
                start: p.pos, start_time: Fix64::ZERO, tick_fraction, reflected: false, contact: None,
            })
        }).collect();
        let n = self.players.len();
        // S017B: complete each pair once, then apply the collected lines together.
        let mut expired_twins = Vec::new();
        let mut twin_lines = Vec::new();
        // 撒弹线/滚动火球产出的扇形子弹收集：(owner, pos, dir, bulletspeed)
        let mut spawn: Vec<(u32, Vec2, Vec2, Fix64)> = Vec::new();
        // T3b 命中的子弹生成的回返镖：(owner, pos, dir, speed)
        let mut returners: Vec<(u32, Vec2, Vec2, Fix64)> = Vec::new();
        // 098b AoE 爆炸（陨石命中/到期）：中心 KI 全额、线性距离衰减到 20%（近似 qI 衰减）。
        let mut expiry_blasts: Vec<ExpiryBlast> = Vec::new();
        // 陨石落点（098c `oB`）：(owner, 落点, 半径, 中心伤害, kb_ji, 衰减分母)
        let mut delayed_blasts: Vec<(u32, Vec2, Fix64, Fix64, Fix64, Fix64)> = Vec::new();
        // 碎裂/侧弹生成队列（B4：S009 目标形态到点碎裂、区域形态螺旋侧弹）
        // (owner, 位置, 速度, gx, 速度标量, 弹半径, 寿命, kb_ji)
        let mut spawn_bullets: Vec<SpawnBullet> = Vec::new();
        // S009 A 形态到点生成的「碎片」：(owner, 位置, 速度(250/s 沿父弹方向), gx, kb_ji)
        let mut fragment_spawns: Vec<SpawnFragment> = Vec::new();
        // S018B 力场弹到点生成的力场：(owner, 位置, 半径, 每秒伤, 每秒治, 持续)
        let mut star_spawns: Vec<(u32, Vec2, Fix64, Fix64, Fix64, Fix64)> = Vec::new();
        // 098c 回旋镖回程到位结算：(owner, 位置, gx, kb_ji) —— 对命中半径 qI 内目标 AOE（距离衰减）。
        let mut bob_home: Vec<(usize, u32)> = Vec::new();
        let eps = Fix64::from_num(1.0 / 65536.0);

        // 1) 推进整帧：倒计时 / 生命周期 / 弹体飞行
        for (index, pr) in ps.iter_mut().enumerate() {
            match &mut pr.kind {
                ProjectileKind::DelayedBlast { radius, damage, kb_ji, falloff_denom, remaining } => {
                    // 陨石落点（098c `oB`）：倒计时结束 → 以落点为中心 AOE（伤害随距离衰减）。
                    *remaining -= dt;
                    if *remaining <= Fix64::ZERO {
                        pr.alive = false;
                        delayed_blasts.push((pr.owner, pr.pos, *radius, *damage, *kb_ji, *falloff_denom));
                    }
                }
                ProjectileKind::Rock { fuse, .. } => {
                    *fuse -= dt;
                    if *fuse <= Fix64::ZERO {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Decoy { lifetime, .. } => {
                    *lifetime -= dt;
                    if *lifetime <= Fix64::ZERO {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Clone { owner, offset, fire_timer, remaining, .. } => {
                    // 镜像分身：每帧贴到施法者 + 固定偏移（模仿移动）；倒计时归零消失。
                    // 开火倒计时在此递减（本段是 &mut 借用）；到点后的发射在 2) 段碰撞循环里做。
                    if let Some(o) = self.players.get(*owner as usize) {
                        if o.alive {
                            pr.pos = o.pos + *offset;
                        }
                    }
                    *remaining -= dt;
                    *fire_timer -= dt;
                    if *remaining <= Fix64::ZERO {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Bullet { dir, speed, remaining, .. } => {
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Rolling { dir, speed, remaining, .. } => {
                    // 滚动火球：沿定速直线滚动，范围耗尽则消失。
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::ScatterLine { dir, speed, remaining, scatter } => {
                    // 撒弹线：沿方向飞行；到终点(E3 Burst)或沿途(E3b Periodic)撒扇形弹。
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    let expired = *remaining < eps;
                    if expired {
                        pr.alive = false;
                    }
                    match scatter {
                        ScatterKind::Burst { count, step_rad, bullet_speed } => {
                            // 到终点一次性撒一个扇形（从 -count/2 步进到 +count/2）
                            if expired {
                                let mut bdir = *dir;
                                bdir = crate::fix::rotate_ccw(bdir, -*step_rad * Fix64::from_num(*count as f64 / 2.0));
                                for _ in 0..*count {
                                    spawn.push((pr.owner, pr.pos, bdir, *bullet_speed));
                                    bdir = crate::fix::rotate_ccw(bdir, *step_rad);
                                }
                            }
                        }
                        ScatterKind::Periodic { interval, elapsed, bullet_speed, turn_rad, .. } => {
                            // 每 interval 撒一发，并让方向转过 turn_rad
                            *elapsed += dt;
                            while *elapsed >= *interval {
                                *elapsed -= *interval;
                                spawn.push((pr.owner, pr.pos, *dir, *bullet_speed));
                                *dir = crate::fix::rotate_ccw(*dir, *turn_rad);
                            }
                        }
                    }
                }
                ProjectileKind::Missile { dir, speed, remaining, .. } => {
                    // 追踪导弹：锁定最近敌人全速直追（原版 `velocity = dir*Speed`）
                    if let Some(tgt) = self.nearest_enemy(pr.pos, pr.owner) {
                        let want = (tgt - pr.pos).normalized();
                        *dir = if want.length_squared() == Fix64::ZERO { *dir } else { want };
                    }
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Boomerang { vel, accelerate, life, owner_pos, .. } => {
                    // 回旋镖：速度矢量每帧朝施法者拉拽（原版 `velocity += (sender-pos)*a`）
                    *vel += (*owner_pos - pr.pos) * (*accelerate * dt);
                    pr.pos += *vel * dt;
                    *life -= dt;
                    if *life < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Banana { dir, speed, turn, life, .. } => {
                    // 双香蕉：沿方向并以固定角速度旋转（曲线飞行）
                    pr.pos += *dir * (*speed * dt);
                    *dir = crate::fix::rotate_ccw(*dir, *turn * dt);
                    *life -= dt;
                    if *life < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Chain { dir, speed, life, last_target, owner, turn_delay, .. } => {
                    // 链镖/跳弹：转镖先沿直线飞行 turn_delay 秒，之后才追踪最近敌人（排除上一个目标与施法者）。
                    if *turn_delay > Fix64::ZERO {
                        *turn_delay -= dt;
                    } else if let Some(tgt) = self.nearest_enemy_excl(pr.pos, *owner, *last_target) {
                        let want = (tgt - pr.pos).normalized();
                        *dir = if want.length_squared() == Fix64::ZERO { *dir } else { want };
                    }
                    pr.pos += *dir * (*speed * dt);
                    *life -= dt;
                    if *life < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::BonusBomb { dir, speed, remaining, .. } => {
                    // 蓄力炸弹：直线飞行，射程耗尽则消失
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Returner { dir, speed, owner, .. } => {
                    // 回返镖：全速飞回施法者
                    if let Some(p) = self.players.get(*owner as usize) {
                        if p.alive {
                            let want = (p.pos - pr.pos).normalized();
                            *dir = if want.length_squared() == Fix64::ZERO { *dir } else { want };
                        }
                    }
                    pr.pos += *dir * (*speed * dt);
                }
                ProjectileKind::Tether { owner, anchor, remaining, beam, .. } => {
                    // 098c 断链（`DA` 4288 / 4294-4338）：
                    //   任一端不存在（施法者死亡 / 柱被摧毁）→ `aR`；
                    //   `Rr≤89` 仅对**玩家锚点且非红链队友/柱**（`beam=false`）生效；
                    //   红链队友/柱子另有定时（`remaining: Some`）。
                    let owner_alive = self.players.get(*owner as usize).is_some_and(|p| p.alive);
                    let anchor_alive = match anchor {
                        TetherAnchor::Player(a) => self.players.get(*a as usize).is_some_and(|p| p.alive),
                        TetherAnchor::Obstacle(oid) => self.obstacles.iter().any(|o| o.id == *oid),
                    };
                    let mut ended = !owner_alive || !anchor_alive;
                    if !ended && !*beam {
                        if let TetherAnchor::Player(a) = anchor {
                            if let (Some(o), Some(t)) =
                                (self.players.get(*owner as usize), self.players.get(*a as usize))
                            {
                                if (t.pos - o.pos).length() <= Fix64::from_num(89.0) {
                                    ended = true;
                                }
                            }
                        }
                    }
                    if let Some(rem) = remaining {
                        *rem -= dt;
                        if *rem < eps {
                            ended = true;
                        }
                    }
                    if ended {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Gravity { dir, speed, remaining, .. } => {
                    // 引力·暗物质：从施法者向目标点直线飞行（098c `Jc`/`bO`：速度 400/s），
                    // 寿命 2.25s（≈range 900 / speed 400）；飞行途中拉拽+伤害附近敌人。
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::Star { remaining, .. } => {
                    *remaining -= dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::BindLine { dir, speed, fired, count, end, .. } => {
                    // 束缚线：后一点向前收拢（简化：从起点向 end 移动一点）
                    if *fired < *count {
                        pr.pos += *dir * (*speed * dt);
                        let d = *end - pr.pos;
                        if d.length_squared() <= (*speed * dt) * (*speed * dt) {
                            *fired = *count; // 收拢到位
                        }
                    }
                }
                ProjectileKind::PushBullet { dir, speed, remaining, .. } => {
                    // 撞击迟缓弹：直线飞行
                    pr.pos += *dir * (*speed * dt);
                    *remaining -= *speed * dt;
                    if *remaining < eps {
                        pr.alive = false;
                    }
                }
                ProjectileKind::W098b { proj, vel, speed, radius, remaining, blast, ignite, target, bob_phase, gx, kb_ji, forward_dir, out_dist, emit_cooldown, emit_angle, lateral, on_hit, weaken_armed, blast_on_expiry, blast_dmg, blast_floor, debuff_dur, s009_role, .. } => {
                    if *on_hit == crate::skill::W098bOnHit::CarrySelf {
                        continue;
                    }
                    // A fireball's last path ends at its expiry time, even within a tick.
                    if fireball_sweeps[index].is_some() && *remaining <= dt {
                        if *remaining > Fix64::ZERO {
                            pr.pos += *vel * *remaining;
                            *remaining = Fix64::ZERO;
                        } else {
                            pr.alive = false;
                        }
                        continue;
                    }
                    // 098b 弹体运动学：Straight/Bounce 直线（Bounce 的重定向在命中分支做）；
                    // Homing 全速直追锁定目标；Boomerang 走三阶段状态机（见下）。
                    // 到期时带 blast 的弹体（陨石）在原地爆炸。
                    //
                    // 【回旋镖不走通用寿命逻辑】098c 里它的生命周期由自己的回调链控制
                    // （`ev`出程 → `ub`回程弧 → `sb`/`Tb`飞回），且**没有”到期爆炸“**。
                    let is_boomerang = *proj == crate::skill::W098bProjKind::Boomerang;
                    if !is_boomerang {
                    *remaining -= dt;
                    if *remaining <= Fix64::ZERO {
                        if *on_hit == crate::skill::W098bOnHit::TwinSilence {
                            if pr.alive {
                                expired_twins.push(index);
                            }
                            continue;
                        }
                        pr.alive = false;
                        // S013A 换位（098c `KB`，`Gv=si`）：**没命中任何东西**时把施法者搬到落点
                        //（`set K[cb]=K[nr]; L[cb]=L[nr]`，`cb=Fv[nr]=ii` 施法者）。命中则走 `LB` 换位、不搬。§21.1④
                        if *on_hit == crate::skill::W098bOnHit::SwapTarget {
                            if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                o.pos = pr.pos;
                            }
                        }
                        // S014A 到点重定向（098c `rc`，13173）：未命中时找**最近的、非施法者的对象**
                        // （不过滤队伍）→ 以 600/s 转向它继续飞，寿命改 `(1+.1×ei)×7/6`；
                        // “只重定向一次”用 `target` 置位来标记（对应 098c `rc` 里的 `set Gv[nr]=null`）。
                        // 若一个别的对象都没有（`zO==0`）：098c 不销毁弹体，只把寿命续 `(1+.1×ei)×9/8`，
                        // 且 **不清空 `Gv`** → 到期还会再试一次。
                        if *on_hit == crate::skill::W098bOnHit::DrainSlow && target.is_none() {
                            let ei = self
                                .players
                                .get(pr.owner as usize)
                                .map(|p| p.mastery[2] as f64) // ei = 时间精通（第三项）
                                .unwrap_or(0.0);
                            let mut best: Option<(Fix64, u32, Vec2)> = None;
                            for q in self.players.iter() {
                                if !q.alive || q.id == pr.owner {
                                    continue;
                                }
                                let ds = (q.pos - pr.pos).length_squared();
                                if best.map(|(b, _, _)| ds < b).unwrap_or(true) {
                                    best = Some((ds, q.id, q.pos));
                                }
                            }
                            match best {
                                Some((_, tid, qpos)) => {
                                    let d = qpos - pr.pos;
                                    if d.length_squared() > Fix64::ZERO {
                                        *vel = d.normalized() * Fix64::from_num(REEAIM_SPEED);
                                        *remaining = Fix64::from_num((1.0 + 0.1 * ei) * 7.0 / 6.0);
                                        *target = Some(tid); // 记录目标 + 兼作“已重定向”标记
                                        pr.alive = true; // 不销毁，继续飞
                                    }
                                }
                                None => {
                                    *remaining = Fix64::from_num((1.0 + 0.1 * ei) * 9.0 / 8.0);
                                    pr.alive = true; // 不销毁，直线飞完这段寿命
                                }
                            }
                        }
                        // S014B（削弱）两段寿命（098c `ic` 13242，注册为 B 的 `Gv=pi`）：
                        //   首段到期 → 置 `bv=Nv=true`（此后才能命中**友军与施法者本人**“…including yourself”）
                        //   并续命 `(1+.1ei)` 秒（`set ev[nr]=(1+.1*ei[Vv[nr]])`）；
                        //   次段到期 → `call IA(nr)` 销毁（保持 `pr.alive=false`）。
                        if *on_hit == crate::skill::W098bOnHit::Weaken && !*weaken_armed {
                            let ei = self
                                .players
                                .get(pr.owner as usize)
                                .map(|p| p.mastery[2] as f64)
                                .unwrap_or(0.0);
                            *weaken_armed = true; // `bv/Nv=true`
                            *remaining = Fix64::from_num(1.0 + 0.1 * ei);
                            pr.alive = true;
                        }
                        // 098c：`Gv`（自然到寿）**不一定**爆炸——S000 火球的炸写在 `Jv`（`Xb`，被打掉时），
                        // S008B 岩浆的 `Gv[Nb]=ba` 才是“到寿爆炸”。用 `blast_on_expiry` 区分。
                        if let Some(br) = blast {
                            if *blast_on_expiry {
                                expiry_blasts.push((pr.owner, pr.pos, *br, *blast_dmg, *kb_ji, *blast_floor, None));
                            }
                        }
                        // S009·目标形态到点（098c `DB` → `dB`）：生成 **1 个「碎片」**（速度 250 沿父弹
                        // 速度方向、寿命 0.48s、半径 50、`xv=1`），碎片随后每 0.12s 自行喷 2 枚小子弹。
                        if *s009_role == S009_ROLE_A_PARENT {
                            let dirv = if vel.length() > Fix64::ZERO {
                                vel.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            };
                            fragment_spawns.push((pr.owner, pr.pos, dirv * Fix64::from_num(250.0), *gx, *kb_ji));
                        }
                        // S018B 力场弹到点（098c `Mc` → `Lc`）：在弹体位置生成力场（伤敌/奶队友）。
                        if *on_hit == crate::skill::W098bOnHit::StarField {
                            let heal = ignite.unwrap_or(Fix64::ZERO);
                            // 098c `Lc`：力场持续 `ev = 5*jn[施法者]`（我方按 `jn` 缩放，帧率无关——时长一致即可）。
                            let field_jn = self.players.get(pr.owner as usize).map(|o| o.jn()).unwrap_or(1.0);
                            star_spawns.push((pr.owner, pr.pos, *radius, *gx, heal, *debuff_dur * Fix64::from_num(field_jn)));
                        }
                    }
                    // S009 发射器（098c `CB`/`cB`）：A 碎片每 0.12s 喷 2 枚（绕速度 ±rot(ev)）；
                    // B 父弹每 0.18s 喷 2 枚**反向**（`gv` 与 `gv+180°`，随后 `gv+=30°`）。
                    if *emit_cooldown > Fix64::ZERO {
                        let eim_s009 = self
                            .players
                            .get(pr.owner as usize)
                            .map(|p| 1.0 + 0.1 * p.mastery[2] as f64)
                            .unwrap_or(1.0);
                        *emit_cooldown -= dt;
                        if *emit_cooldown <= Fix64::ZERO {
                            if *s009_role == S009_ROLE_A_FRAGMENT {
                                *emit_cooldown = Fix64::from_num(0.12);
                                let spd = vel.length();
                                if spd > Fix64::ZERO {
                                    let dx = vel.x / spd;
                                    let dy = vel.y / spd;
                                    let ev = *remaining;
                                    let den = Fix64::ONE + ev;
                                    // 098c `CB`：`Dx=(dx∓dy·ev)/(1+ev)`（绕速度小角度旋转）。
                                    let a = Vec2::new((dx - dy * ev) / den, (dy + dx * ev) / den);
                                    let b = Vec2::new((dx + dy * ev) / den, (dy - dx * ev) / den);
                                    let life_a = Fix64::from_num(1.2 * eim_s009);
                                    spawn_bullets.push((pr.owner, pr.pos, a * Fix64::from_num(600.0), *gx, Fix64::from_num(600.0), Fix64::from_num(21.0), life_a, Fix64::from_num(0.65)));
                                    spawn_bullets.push((pr.owner, pr.pos, b * Fix64::from_num(600.0), *gx, Fix64::from_num(600.0), Fix64::from_num(21.0), life_a, Fix64::from_num(0.65)));
                                }
                            } else if *s009_role == S009_ROLE_B_PARENT {
                                // 098c `cB`：速度 750 / Rv20 / 寿命 1（不随 ei）；同一次两枚反向。
                                *emit_cooldown = Fix64::from_num(0.18);
                                let ang = Fix64::from_num(*emit_angle);
                                let d = Vec2::new(crate::fix::cos(ang), crate::fix::sin(ang));
                                let v = Fix64::from_num(750.0);
                                spawn_bullets.push((pr.owner, pr.pos, d * v, *gx, v, Fix64::from_num(20.0), Fix64::ONE, Fix64::from_num(0.65)));
                                spawn_bullets.push((pr.owner, pr.pos, d * Fix64::from_num(-750.0), *gx, v, Fix64::from_num(20.0), Fix64::ONE, Fix64::from_num(0.65)));
                                *emit_angle += 0.5235987755982988; // 30°（098c `gv+=30*bj_DEGTORAD`）
                            } else {
                                *emit_cooldown = Fix64::from_num(0.12);
                            }
                        }
                    }
                    } // end !is_boomerang（回旋镖不走通用寿命/到点逻辑）
                    match proj {
                        crate::skill::W098bProjKind::Straight | crate::skill::W098bProjKind::Magma => {
                            pr.pos += *vel * dt;
                        }
                        crate::skill::W098bProjKind::Bounce => {
                            // 098c S016 A **无逆帧制导**：`Gc` 只设 `hv=Fi`/`Jv=Gi`，**不设 `jv`**
                            //  ⇒ 纯弹道飞行；“弹跳”靠命中 `gc` → `IA` 销毁 → `Fc` 用**提前量**重算下一段速度
                            //  （见 `bounce_redirs`）。
                            //  ❗曾经错把它当成 `mb`（那是 **S003** 的 `fi`；`fi`≠`Fi`）而加了逐帧制导——已删。
                            pr.pos += *vel * dt;
                        }
                        crate::skill::W098bProjKind::Homing => {
                            // S003 追踪弹（098c `mb`/`Mb`）：每帧 `Q=.98Q+.02*v*dir`（v=**1000/s**）；
                            // 目标失效 → 在 700 内重找最近敌方继续追（而非保持原向直飞）。
                            // 注：回血球/魂（DrainOrb/SoulReturn）也用 Homing 运动，但朝施法者直飞、
                            // 不做目标制导，故仅对 `on_hit==Ki`（追踪弹）启用。
                            if *on_hit == crate::skill::W098bOnHit::Ki {
                                let alive = (*target)
                                    .and_then(|tid| self.players.get(tid as usize))
                                    .filter(|t| t.alive)
                                    .map(|t| t.pos);
                                let dest = match alive {
                                    Some(p) => Some(p),
                                    None => {
                                        *target = nearest_enemy_within(&self.players, pr.pos, pr.owner, Fix64::from_num(W098B_REFIND_RADIUS));
                                        (*target).and_then(|tid| self.players.get(tid as usize)).map(|t| t.pos)
                                    }
                                };
                                if let Some(dst) = dest {
                                    let d = dst - pr.pos;
                                    if d.length() > Fix64::ZERO {
                                        *vel = *vel * Fix64::from_num(0.98)
                                            + d.normalized() * Fix64::from_num(W098B_STEER_SPEED * 0.02);
                                    }
                                }
                            }
                            // 098c `ZB`(回血球)/`cc`(魂)：**朝施法者直飞**（`K+=speed·dir`）——`Q=S=0` 纯位移。
                                // （此前只写了“距 64 内到达”而**漏了移动**，导致球/魂停在原地。）
                            if *on_hit == crate::skill::W098bOnHit::DrainOrb
                                || *on_hit == crate::skill::W098bOnHit::SoulReturn
                            {
                                if let Some(o) = self.players.get(pr.owner as usize) {
                                    let d = o.pos - pr.pos;
                                    if d.length_squared() > Fix64::ZERO {
                                        *vel = d.normalized() * *speed;
                                    }
                                }
                            }
                            // S014 回血球（098c `ZB`）：飞向施法者，**距 64 内** → 治疗 `gx` 并销毁。
                            if *on_hit == crate::skill::W098bOnHit::DrainOrb {
                                if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                    if o.alive
                                        && (o.pos - pr.pos).length() <= Fix64::from_num(ORB_ARRIVE_RADIUS)
                                    {
                                        let healed = (o.max_hp - o.hp).min(*gx);
                                        o.hp += healed;
                                        // 098c `ZB`→`PX(施法者,gv)`→`DX(gv/2)`：按**名义** `gv/2` 扣张力
                                        // （非 clamp 后的 `healed`）。
                                        o.mana = (o.mana - gx.to_num::<f64>() / 2.0).max(0.0);
                                        pr.alive = false;
                                    }
                                }
                            }
                            // S016B 魂回飞（098c `cc` 13633）：命中后生成的魂飞回施法者，
                            // **距 64 内** 才清 `S016` 冷却（`Nc`）并销毁——不是命中瞬间清。
                            if *on_hit == crate::skill::W098bOnHit::SoulReturn {
                                if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                    if o.alive
                                        && (o.pos - pr.pos).length() <= Fix64::from_num(ORB_ARRIVE_RADIUS)
                                    {
                                        o.caster.reset_cooldown(crate::skill::SkillId::S016);
                                        pr.alive = false;
                                    }
                                }
                            }
                            pr.pos += *vel * dt;
                        }
                        crate::skill::W098bProjKind::Boomerang => {
                            // 098c 回旋镖三阶段（`Ub` 出程 → `ub` 回程弧 → `sb`/`Tb` 飞回施法者）；
                            // 本阶段计时器就是 `remaining`（回旋镖不走通用寿命逻辑）。
                            let dir = *forward_dir;
                            let perp = Vec2::new(-dir.y, dir.x);
                            // 前向减速度 `yb = -speed²/(2·out_dist)`；横向加速度 `Yb = -speed·lateral/out_dist`。
                            let yb = -(*speed * *speed) / (Fix64::from_num(2.0) * *out_dist);
                            let yb_lat = -(*speed * *lateral) / *out_dist;
                            let out_secs = *out_dist * Fix64::from_num(2.0) / *speed; // `ev`（098c）
                            match *bob_phase {
                                BoomerangPhase::Out => {
                                    *vel += (dir * yb + perp * yb_lat) * dt;
                                    *remaining -= dt;
                                    if *remaining <= Fix64::ZERO {
                                        // 098c `ub`：出程寿命尽 → 镜像加速度（`U=Y,w=z`），时长 `gv = ev-0.15s`。
                                        *bob_phase = BoomerangPhase::Return;
                                        *remaining = out_secs - Fix64::from_num(0.15);
                                    }
                                }
                                BoomerangPhase::Return => {
                                    // 回程弧：横向加速度反向（098c `ub`）。
                                    *vel += (dir * yb - perp * yb_lat) * dt;
                                    *remaining -= dt;
                                    if *remaining <= Fix64::ZERO {
                                        // 098c `sb`：只清**加速度**（`U=0,w=0`）、切 `jv=Tb`；
                                        // **速度 `Q/S` 保留** → 之后以 1000/s² 向施法者平滑转向（不是瞬转）。
                                        *bob_phase = BoomerangPhase::Home;
                                        *remaining = Fix64::ZERO; // Home 阶段不再计时（施法者死时重设）
                                    }
                                }
                                BoomerangPhase::Home => {
                                    // 098c `Tb`：朝施法者单位（`Xn[施法者]`）以 1000/s 追、转向加速度 1000/s²；
                                    // 距 75 内销毁；施法者已死 → 再飞 1.5s 消失。
                                    let owner_alive = self
                                        .players
                                        .get(pr.owner as usize)
                                        .map(|p| p.alive)
                                        .unwrap_or(false);
                                    if !owner_alive {
                                        *remaining += dt; // 复用为“施法者死后存活计时”
                                        if *remaining >= Fix64::from_num(1.5) {
                                            pr.alive = false;
                                        }
                                    } else {
                                        let opos = self.players[pr.owner as usize].pos;
                                        let d = opos - pr.pos;
                                        let dist = d.length();
                                        if dist <= Fix64::from_num(75.0) {
                                            pr.alive = false; // 098c `cO<75 → iO(nr,true)`
                                        } else {
                                            // 098c `Tb`：期望速度是**固定 1000/s**（`vx=$3E8*.03*dx/cO - Q[nr]`，
                                            // $3E8=1000），**不是镖自身的 speed(1500)**；
                                            // 加速度 = 30*0.03 = 0.9/tick → 1000/s²（每秒尺度）。
                                            let want = d.normalized() * Fix64::from_num(1000.0);
                                            let diff = want - *vel;
                                            let dv = diff.length();
                                            if dv > Fix64::ZERO {
                                                *vel += diff.normalized() * Fix64::from_num(1000.0) * dt;
                                            }
                                        }
                                    }
                                }
                            }
                            pr.pos += *vel * dt;
                        }
                    }
                }
            }
        }

        for index in expired_twins {
            twin_lines.extend(finish_twins(&mut ps, index));
        }

        self.resolve_fireball_contacts(&mut ps, &mut fireball_sweeps, player_motion, dt, &mut expiry_blasts);

        // 链弹撞柱时建立锚定 Tether（1b 循环借用 `ps`，不能直接 push，故用旁路队列）。
        let mut pillar_tether_spawns: Vec<Projectile> = Vec::new();

        // 1b) 弹体撞障碍（柱子）。
        // 旧代码只判了回旋镖，导致火球/滚动火球/导弹/香蕉等**直接穿过柱子**打到后面的人。
        // 现在对所有「会飞行的弹体」统一判定：
        //   - 回旋镖：沿接触法线镜向反弹（原版 BoomerangScript 撞墙 MirrorBy），保留原有手感；
        //   - 其余：被柱子**挡下并消失**（不爆炸、不穿过）。
        // 不参与判定的类型见 `ProjectileKind::obstacle_radius`。
        for (pi, pr) in ps.iter_mut().enumerate() {
            if !pr.alive || fireball_sweeps[pi].is_some() {
                continue;
            }
            if matches!(pr.kind, ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::CarrySelf, .. }) {
                self.advance_carry_missile(pr, dt, player_motion);
                continue;
            }
            let Some(radius) = pr.kind.obstacle_radius() else {
                continue;
            };
            for oi in 0..self.obstacles.len() {
                let o = self.obstacles[oi];
                let delta = pr.pos - o.pos;
                let dist = delta.length();
                let min = radius + o.radius;
                if dist > Fix64::ZERO && dist < min {
                    let normal = delta / dist;
                    if let ProjectileKind::Boomerang { vel, .. } = &mut pr.kind {
                        // D2 原型回旋镖：按 098c 柱面反射式（法向取反、切向保留）反弹。
                        *vel = crate::fix::bounce_off(*vel, normal, Fix64::ONE);
                        pr.pos = o.pos + normal * min; // 推出柱面，避免下帧仍重叠而反复反弹
                    } else if let ProjectileKind::W098b {
                        on_hit: crate::skill::W098bOnHit::SwapTarget,
                        ..
                    } = &mut pr.kind
                    {
                        // S013A 与**柱**互换位置（098c `LB`：`if nv[Vr]==3 then SetUnitX/Y(F[Vr], 施法者原位)`）。
                        // A（`MB`）与 B（`pB`）注册的是**同一个** `hv=qi=Condition(LB)` → 两者都能与柱子对调。
                        // 认证：`LB` 里 `if nv[Vr]==3 then SetUnitX/Y(F[Vr], 施法者原位)` →
                        // 命中 class-3 对象（地图里的“柱子”是单位）时**连它一起搬到施法者原位**，
                        // 即「施法者 ↔ 柱子」互换；随后 `IA(nr)` 销毁弹体。
                        // 我们的柱子是静态圆（`Obstacle{pos,radius}`）→ 交换 `pos` 即可。
                        // 注：玩家当前位置本就不在任何柱内（碰撞解算保证），故被搬过去的柱子不会
                        // 与其他柱子重叠；即使半径差异导致微叠，下一帧碰撞解算会把玩家推开。
                        let caster = pr.owner as usize;
                        if let Some(p) = self.players.get_mut(caster) {
                            let old = p.pos;
                            p.pos = o.pos;
                            p.move_target = None;
                            // 098c `IssueImmediateOrderById` 只清“移动指令”；自定义的 Q/S/U/w（冲刺/击退）继续生效。
                            self.obstacles[oi].pos = old;
                        }
                        pr.alive = false;
                    } else if let ProjectileKind::W098b {
                        proj: crate::skill::W098bProjKind::Boomerang,
                        vel,
                        bob_phase,
                        remaining,
                        ..
                    } = &mut pr.kind
                    {
                        // S004 回旋镖撞柱（098c，两件事同时发生）：
                        // 1) 柱子的 `hv=IN`→`WA()`（8980）：先把弹体推到柱面外（`K[Vr]=K[nr]-Xr*dx`），
                        //    再做**沿接触法线的弹性反射** `v' = v − (1+xv)(v·n)·n`（`xv[镖]=1` → 法向取反、切向保留）。
                        //    ⚠ 不是 `mirror_by`（那是「沿法线直线」镜向：保留法向、翻转切向）——
                        //    正面撞柱会 v 不变→直接穿柱，正是此前的 bug。
                        // 2) 回旋镖自己的 `hv=Sb`（11342）末尾 `call sb()`（11326）：`U=w=0`（清加速度）、
                        //    `jv=Tb`、`ev=0`、`Gv=null` → **立即转入回程**（此后 1000/s² 追施法者，<75 销毁）。
                        //    注意 `Sb` 只在 `nv[Vr]==1`（命中**术士**）时结算伤害/弹开；撞柱**不造成伤害**。
                        *vel = crate::fix::bounce_off(*vel, normal, Fix64::ONE); // xv=1 → 满反弹
                        *bob_phase = BoomerangPhase::Home;
                        *remaining = Fix64::ZERO;
                        pr.pos = o.pos + normal * min; // 推出柱面，避免下帧仍重叠而反复反弹
                    } else if let ProjectileKind::W098b { vel, pillar_bounce: true, pillar_rest, .. } = &mut pr.kind {
                        // 术士之战：火球击中柱子能够反弹（Straight 运动由 vel 驱动）。
                        // 反弹同时仍按 098c 对柱子造成伤害（nx=40 可摧毁），与「被挡下消失」分支一致。
                        // 弹道遵循 098c `WA()`：`v' = v − (1+xv)(v·n)·n` —— 只缩放**法向分量**
                        // （Xv=1 → 法向取反、切向保留；Xv=.75 → 法向 ×(−.75)、切向保留）。
                        // `mirror_by` 是「沿法线所在直线」反射（保留法向、翻转切向），正面撞击时 v 不变，故这里不用它。
                        *vel = crate::fix::bounce_off(*vel, normal, *pillar_rest); // 098c `v − (1+xv)(v·n)n`
                        pr.pos = o.pos + normal * min; // 推出柱面，避免下帧仍重叠而反复反弹
                        let dmg = match &pr.kind {
                            ProjectileKind::W098b { pillar_dmg, .. } => pillar_dmg.to_num::<f64>(),
                            _ => 0.0,
                        };
                        if self.damage_pillar(oi, dmg) {
                            self.obstacles.remove(oi);
                        }
                    } else if let ProjectileKind::W098b {
                        on_hit: crate::skill::W098bOnHit::ChainPull,
                        gx,
                        ..
                    } = &mut pr.kind
                    {
                        // 蓝链撞柱（098c `Sc` 建立 `Fv[caster]=柱`；`DA` 4321 `Q[caster]+=1.4×dir`）。
                        // 链对柱子**不掉血、不引爆**；弹体销毁，链接锚定该柱（`Obstacle.id`）。
                        let oid = self.obstacles[oi].id;
                        if !self.players[pr.owner as usize].mirror_immune() {
                            pillar_tether_spawns.push(Projectile {
                                owner: pr.owner,
                                kind: ProjectileKind::Tether {
                                    owner: pr.owner,
                                    anchor: TetherAnchor::Obstacle(oid),
                                    damage_per_sec: *gx,
                                    beam_dps: Fix64::ZERO,
                                    pull: TetherPull::OwnerToAnchor,
                                    remaining: None, // 098c `DA` 4294 `nv[Vr]==3` 恒真 → 柱链不断
                                    beam: false,
                                    red: false,
                                },
                                pos: pr.pos,
                                alive: true,
                            });
                        }
                        pr.alive = false;
                    } else if let ProjectileKind::W098b {
                        on_hit: crate::skill::W098bOnHit::RedChain,
                        gx,
                        lightning_dmg,
                        ..
                    } = &mut pr.kind
                    {
                        // 红链撞柱（098c `sc` 的 `nv[Vr]==3` 分支 + `DA` 4318）：`YI` 沿线切割
                        // + 施法者 +100 移速 4s（`sc` 7260）+ `4.5×jn` 定时断链（7265）。
                        let oid = self.obstacles[oi].id;
                        if !self.players[pr.owner as usize].mirror_immune() {
                            let jn = self.players.get(pr.owner as usize).map(|p| p.jn()).unwrap_or(1.0);
                            pillar_tether_spawns.push(Projectile {
                                owner: pr.owner,
                                kind: ProjectileKind::Tether {
                                    owner: pr.owner,
                                    anchor: TetherAnchor::Obstacle(oid),
                                    damage_per_sec: *gx,
                                    beam_dps: *lightning_dmg / Fix64::from_num(0.18),
                                    pull: TetherPull::None,
                                    remaining: Some(Fix64::from_num(4.5 * jn)),
                                    beam: true,
                                    red: true,
                                },
                                pos: pr.pos,
                                alive: true,
                            });
                            if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                o.add_buff_fixed(BuffKind::ChainSpeed(100.0), 4.0);
                            }
                        }
                        pr.alive = false;
                    } else if let ProjectileKind::Gravity { dir, .. } = &mut pr.kind {
                        // S018A 暗物质柱碰撞（098c `Jc`：`Av[+3]=true` + `xv=1`）：
                        // 柱子的 `hv=IN`→`WA()` 做**镜面反射** `v'=v−(1+xv)(v·n)n`（xv=1 → 法向取反）；
                        // `Jc` 无 `Jv`/`Gv` 销毁 → 弹体**不销毁**，反弹后继续飞（拉拽效果随之移动）。
                        *dir = crate::fix::bounce_off(*dir, normal, Fix64::ONE);
                        pr.pos = o.pos + normal * min; // 推出柱面，避免下帧反复触发
                    } else {
                        // 098c 柱子可摧毁（nx=40，D9 批次3）：火球类直伤弹命中扣 HP，归零移除
                        //（每轮 re-layout 即重生成）。其余弹体被挡下消失。
                        let dmg = match &pr.kind {
                            ProjectileKind::W098b { pillar_dmg, .. } => pillar_dmg.to_num::<f64>(),
                            ProjectileKind::Bullet { damage, .. } => damage.to_num::<f64>(),
                            _ => 0.0,
                        };
                        if self.damage_pillar(oi, dmg) {
                            // 098c：柱子被摧毁移除（每轮 re-layout 即重生成）；掉落 Shard 待拾取系统
                            self.obstacles.remove(oi);
                        }
                        // 098c：弹体撞柱同样走自己的 `hv` → `IA(nr)` → `Jv`（销毁回调）
                        // ⇒ **S000 火球的 AoE 在撞柱时也会炸**（`Xb`），而 S008B 的 `blast_on_expiry` 与之无关。
                        if let ProjectileKind::W098b { blast: Some(br), blast_dmg, kb_ji, blast_floor, .. } = &pr.kind {
                            expiry_blasts.push((pr.owner, pr.pos, *br, *blast_dmg, *kb_ji, *blast_floor, None));
                        }
                        // 098c `gB`（S009 目标形态父弹）：撞柱也走 `FB`→`IA`→`Jv=gB` ⇒ `xi>0` 的 `SI(5,.8)` + `dB` 碎片；
                        //   碎片方向 = `Y/z` = `-TX`（`FB` 对柱设 `Y[nr]=-TX`，`TX` 为弹→柱）= 远离柱子的 `normal`。
                        if let ProjectileKind::W098b { s009_role: S009_ROLE_A_PARENT, gx: sgx, kb_ji: skb, .. } = &pr.kind {
                            let o = pr.owner;
                            let xi = self.players.get(o as usize).map(|p| p.mastery[1] as f64).unwrap_or(0.0);
                            let (gx_v, kb_v) = (*sgx, *skb);
                            if xi > 0.0 {
                                let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                                expiry_blasts.push((o, pr.pos, radius, Fix64::from_num(5.0), Fix64::from_num(0.8), Fix64::from_num(0.15 * xi), None));
                            }
                            fragment_spawns.push((o, pr.pos, normal * Fix64::from_num(250.0), gx_v, kb_v));
                        }
                        pr.alive = false; // 被柱子挡下：直接消失
                    }
                    break;
                }
            }
        }

        // 2) 判定与收集对玩家的影响：命中伤害 / AOE / 持续伤害 / 爆炸。
        // 每个 (伤害, 来源) 事件在 4) 统一结算；被反弹护盾命中的直射弹只反射方向。
        let mut events: Vec<(u32, Fix64, Option<u32>)> = Vec::new();
        // 持续伤害（每帧 DoT：引力场 / 力场星域 / 锁链 / 滚动火球 / 线束）：
        // **不**触发 098c 的 `Gn×1.1` 伤害成长 —— 原版成长由 `bv[弹体]` 门控（每发弹体命中一次），
        // 若每帧都涨会指数爆炸（1.1^60/s）导致秒杀。
        let mut dot_events: Vec<(u32, Fix64, Option<u32>)> = Vec::new();
        let mut heals: Vec<(u32, Fix64)> = Vec::new(); // 力场治疗（B4-Y）
        let mut explode: Vec<ProjExplosion> = Vec::new();
        let mut pushes: Vec<(u32, Vec2, f64, bool)> = Vec::new(); // (受害者 id, 击退方向, 时长, 098b 衰减模型?)
        let mut reflect_bullets: Vec<(usize, u32, Vec2)> = Vec::new(); // (proj 下标, 盾主, 弹→盾单位法线)
        // 098b 弹跳弹重定向：(proj 下标, 本次受害者, 衰减后 gx, 朝下一目标的速度)。
        let mut bounce_redirs: Vec<(usize, u32, Fix64, Vec2)> = Vec::new(); // (proj, 已命中受害者, 新 gx, 新速度)
        // S005 反射盾：(proj 下标, 盾主, 弹→盾单位法线)。命中带盾目标且类别可反射时入队，不结算伤害。
        let mut reflect_projs: Vec<(usize, u32, Vec2)> = Vec::new();
        // 098b on_hit 控制效果：(受害者, Tied 时长)。
        let mut debuffs: Vec<(u32, f64, u32)> = Vec::new(); // (受害者, 时长, 施法者 owner) —— jn 比率用
        let mut phoenix_marks: Vec<(u32, PhoenixMark)> = Vec::new();
        // 链体（锁链）生成：命中落地为持久 Tether，逐帧对绑定目标施加每秒伤害并按 pull_speed 符号拉拽。
        let mut tether_spawns: Vec<Projectile> = Vec::new();
        // 镜像分身（C 栏）火球生成：Clone 倒计时到点时朝最近敌人发射的火弹。
        let mut mirror_fires: Vec<Projectile> = Vec::new();
        // 镜像分身开火待写回队列：(分身下标, 方向, 伤害) —— 计时器重置需 &mut，延后到 2c3 段。
        let mut mirror_fire_queue: Vec<(usize, Vec2, Fix64)> = Vec::new();
        // 陨石灼烧 Scorched debuff：(受害者, 时长, 施法者 owner)。
        let mut debuffs_scorched: Vec<(u32, f64, u32)> = Vec::new();
        // S014 回血球生成队列：(施法者, 生成位置, 治疗量)。
        let mut spawn_orbs: Vec<(u32, Vec2, Fix64)> = Vec::new();
        // S014 汲取：平面移速转移队列 (受害者, 增量, 时长s, 施法者 owner)。
        let mut speed_steals: Vec<(u32, f64, f64, u32)> = Vec::new();
        // S014 汲取·削弱：Gn（输出倍率）乘子队列 (受害者, 乘子, 时长s, 施法者 owner)。
        let mut gn_mults: Vec<(u32, f64, f64, u32)> = Vec::new();
        // S014 回血球生成队列 (施法者, 生成位置, 治疗量) —— 飞回施法者，抵达 64 内治疗。
        let mut drain_orbs: Vec<(u32, Vec2, Fix64)> = Vec::new();
        // S016B 魂回飞生成队列 (施法者, 生成位置) —— 飞回施法者，抵达 64 内清 `S016` 冷却（098c `cc`）。
        let mut recharge_souls: Vec<(u32, Vec2)> = Vec::new();
        // S014 重定向队列 (proj 下标, 排除的玩家, 速度, 新寿命s, 只要敌方=true)。
        let mut re_aims: Vec<(usize, u32, f64, f64, bool)> = Vec::new();
        // S014B：命中友军后要把 `bv/Nv` 置回 false（每 cast 只增益一次）——命中段是 `&pr.kind`
        // 不可变借用，故延后到 2c 段写回。
        let mut weaken_disarm: Vec<usize> = Vec::new();
        // S003 自撞 “Burn out”（098c `lb`：`set Q[Vr]=.2*Q[Vr]`）——命中段是 `&pr.kind` 不可变借用，延后写回。
        let mut homing_burnouts: Vec<u32> = Vec::new();
        // 098b 命中点燃场（S003/S004 无）：命中处生成 2.5s DoT 区域（复用 Star 的区域伤害逻辑）。
        let mut ignites: Vec<(u32, Vec2, Fix64, Fix64)> = Vec::new(); // (owner, 命中点, DoT 总量, 时长 s)
        let mut pancakes: Vec<(u32, f64, u32)> = Vec::new(); // 「肉饼」减速（B4 岩浆滚石）(受害者,时长,owner)
        let mut slows: Vec<(u32, f64)> = Vec::new(); // 汲取·减速（B4-T）
        let mut silences: Vec<(u32, f64, u32)> = Vec::new(); // 禁锢·沉默（B4-Y）(受害者,时长,owner)
        // 沉默来源：(施法者 owner, 受害者)，用于「一次沉默 ≥3 目标」播报（098c Silencer）。
        let mut silence_src: Vec<(u32, u32)> = Vec::new();

        for (pi, pr) in ps.iter_mut().enumerate() {
            if !pr.alive {
                // 倒计时耗尽：石头原地爆炸
                if let ProjectileKind::Rock { radius, damage, bomb_force, .. } = pr.kind {
                    explode.push(ProjExplosion {
                        pos: pr.pos,
                        owner: pr.owner,
                        radius,
                        damage,
                        bomb_force,
                    });
                }
                // 蓄力炸弹射程耗尽未命中 → 施法者 damageplus 归零（原版 JumbScript.OnDestroy　!bonus）
                if let ProjectileKind::BonusBomb { owner, .. } = pr.kind {
                    if let Some(p) = self.players.get_mut(owner as usize) {
                        p.damageplus = 0.0;
                    }
                }
                continue;
            }
            // 链镖/跳弹族单独处理（需改动 Chain 内部状态以完成跳跃，交给可变分支）
            if matches!(pr.kind, ProjectileKind::Chain { .. }) {
                if let ProjectileKind::Chain { damage, heal, ratio, ratio_decay, life, last_target, owner, max_chain, hit_count, turn_delay, .. } = &mut pr.kind {
                    let lt = *last_target;
                    if let Some((victim, _dd)) =
                        nearest_hit_with_skip(&self.players, pr.pos, *owner, Fix64::from_num(0.6), lt)
                    {
                        let dmg = *damage * *ratio;
                        events.push((victim, dmg, Some(*owner)));
                        if *heal > Fix64::ZERO {
                            if let Some(p) = self.players.get_mut(*owner as usize) {
                                if p.alive {
                                    let healed = (p.max_hp - p.hp).min(*heal);
                                    p.hp += healed;
                                }
                            }
                        }
                        // T3b 蓄力：命中一次 +0.3
                        if *heal == Fix64::ZERO && *ratio_decay == Fix64::ZERO {
                            if let Some(p) = self.players.get_mut(*owner as usize) {
                                p.damageplus += 0.3;
                            }
                        }
                        let next_ratio = *ratio - *ratio_decay;
                        *last_target = victim;
                        *hit_count += 1;
                        *turn_delay = Fix64::ZERO; // 已命中，后续跳跃直接追踪
                        // 命中后：伤害倍率衰减到 0 或链跳数达上限 → 消失；否则继续跳（重置生命/衰减倍率）。
                        // 修复“吸血/跳弹无限往返”：max_chain 硬上限，加上不再无条件重置 life 也能自然耗尽。
                        let dead = next_ratio <= Fix64::ZERO || *hit_count >= *max_chain;
                        if dead {
                            pr.alive = false;
                        } else {
                            *ratio = next_ratio;
                            *life = Fix64::from_num(1.5);
                        }
                    }
                }
                continue;
            }
            // 回返镖（T3b）：回到施法者身边则刷新其 cd 并自毁；顺路命中其他敌人则伤+推
            if matches!(pr.kind, ProjectileKind::Returner { .. }) {
                let is_returner = matches!(pr.kind, ProjectileKind::Returner { .. });
                let _ = is_returner;
                let (owner, radius) = match pr.kind {
                    ProjectileKind::Returner { owner, radius, damage, push_power, push_time, .. } => {
                        // 碰到施法者
                        if let Some(p) = self.players.get(owner as usize) {
                            if p.alive {
                                let rr = radius + p.radius;
                                if (p.pos - pr.pos).length_squared() <= rr * rr {
                                    if let Some(po) = self.players.get_mut(owner as usize) {
                                        po.caster.reset_cooldown(crate::skill::SkillId::T3Fast2);
                                    }
                                    pr.alive = false;
                                }
                            }
                        }
                        // 顺路命中敌人
                        if let Some((victim, dd)) = nearest_hit(&self.players, pr.pos, owner, radius) {
                            events.push((victim, damage, Some(owner)));
                            if dd.length_squared() > Fix64::ZERO {
                                pushes.push((victim, dd.normalized() * push_power, push_time.to_num::<f64>(), false));
                            }
                        }
                        (owner, radius)
                    }
                    _ => unreachable!(),
                };
                let _ = (owner, radius);
                continue;
            }
            match &pr.kind {
                ProjectileKind::Bullet { damage, radius, .. } => {
                    // 直射弹只碰敌人，与其他普通投射物共用敌友过滤和最近目标判定。
                    if let Some((victim, delta)) = nearest_hit(&self.players, pr.pos, pr.owner, *radius) {
                        if self.players[victim as usize].shield() {
                            // 反射：法线 = 从弹体指向受害者（盾心）= 098c `fC` 的 `dx,dy`。
                            reflect_bullets.push((pi, victim, delta));
                        } else {
                            pr.alive = false;
                            events.push((victim, *damage, Some(pr.owner)));
                        }
                    }
                }
                ProjectileKind::Missile { damage, radius, push_power, .. } => {
                    // 导弹：命中即爆炸伤+击退
                    let mut hit_any = false;
                    for j in 0..n {
                        let p = &self.players[j];
                        if !p.alive || p.id == pr.owner {
                            continue;
                        }
                        if (p.pos - pr.pos).length_squared() <= *radius * *radius {
                            hit_any = true;
                            break;
                        }
                    }
                    if hit_any {
                        pr.alive = false;
                        explode.push(ProjExplosion {
                            pos: pr.pos,
                            owner: pr.owner,
                            radius: *radius,
                            damage: *damage,
                            bomb_force: *push_power,
                        });
                    }
                }
                ProjectileKind::Boomerang { damage, radius, push_time, push_power, .. } => {
                    // 回旋镖：命中最近玩家 → 直接伤害 + 沿弹体方向击退（原版 BombExplode）
                    if let Some((victim, dd)) = nearest_hit(&self.players, pr.pos, pr.owner, *radius) {
                        pr.alive = false;
                        events.push((victim, *damage, Some(pr.owner)));
                        if dd.length_squared() > Fix64::ZERO {
                            pushes.push((victim, dd.normalized() * *push_power, push_time.to_num::<f64>(), false));
                        }
                    }
                }
                ProjectileKind::Banana { damage, radius, push_time, push_power, .. } => {
                    // 香蕉弹：命中即直接伤害 + 击退
                    if let Some((victim, dd)) = nearest_hit(&self.players, pr.pos, pr.owner, *radius) {
                        pr.alive = false;
                        events.push((victim, *damage, Some(pr.owner)));
                        if dd.length_squared() > Fix64::ZERO {
                            pushes.push((victim, dd.normalized() * *push_power, push_time.to_num::<f64>(), false));
                        }
                    }
                }
                ProjectileKind::Rolling { dir, damage_per_sec, radius, .. } => {
                    // 滚动火球：覆盖到的敌人每帧持续掉血（DoT）
                    for j in 0..n {
                        let p = &self.players[j];
                        if !p.alive || p.id == pr.owner {
                            continue;
                        }
                        let rr = *radius + p.radius;
                        if (p.pos - pr.pos).length_squared() <= rr * rr {
                            dot_events.push((p.id, *damage_per_sec * dt, Some(pr.owner)));
                        }
                    }
                    let _ = dir;
                }
                ProjectileKind::BonusBomb { damage, radius, push_power, push_time, owner, .. } => {
                    // 蓄力炸弹命中：伤+推+damageplus+生成回返镖
                    if let Some((victim, dd)) = nearest_hit(&self.players, pr.pos, *owner, *radius) {
                        pr.alive = false;
                        events.push((victim, *damage, Some(*owner)));
                        if dd.length_squared() > Fix64::ZERO {
                            pushes.push((victim, dd.normalized() * *push_power, push_time.to_num::<f64>(), false));
                        }
                        if let Some(p) = self.players.get_mut(*owner as usize) {
                            p.damageplus += 0.3;
                        }
                        // 原地生成回返镖（朝 owner 方向）
                        let back = self.players[*owner as usize].pos - pr.pos;
                        let bdir = if back.length_squared() == Fix64::ZERO { Vec2::new(Fix64::ONE, Fix64::ZERO) } else { back.normalized() };
                        returners.push((*owner, pr.pos, bdir, Fix64::from_num(14.0)));
                    }
                }
                ProjectileKind::Tether { owner, anchor, damage_per_sec, beam_dps, beam, .. } => {
                    // 本体伤害只对**敌方术士锚点**结算（098c `DA` 4301/4308 仅 `cn!=cn`；柱子/队友不掉血）。
                    // 镜像分身免疫：被链目标处于 Mirror 期间不结算。
                    let anchor_player = match anchor {
                        TetherAnchor::Player(a) => Some(*a),
                        TetherAnchor::Obstacle(_) => None,
                    };
                    if let Some(a) = anchor_player {
                        let owner_team = self.players.get(*owner as usize).map(|p| p.team);
                        let enemy = self.players.get(a as usize).map(|p| p.team) != owner_team;
                        if enemy
                            && !self.players.get(a as usize).is_some_and(|p| p.has_buff(BuffKind::Mirror))
                        {
                            dot_events.push((a, *damage_per_sec * dt, Some(*owner)));
                        }
                    }
                    if *beam {
                        // 红链 `YI`：沿 施法者↔锚点 线段穿过的所有敌人（098c `.7+.3×Yr`/je）。
                        let from = self.players.get(*owner as usize).map(|p| p.pos).unwrap_or(Vec2::ZERO);
                        let to = anchor_player
                            .and_then(|a| self.players.get(a as usize).map(|p| p.pos))
                            .or_else(|| match anchor {
                                TetherAnchor::Obstacle(oid) => {
                                    self.obstacles.iter().find(|o| o.id == *oid).map(|o| o.pos)
                                }
                                _ => None,
                            });
                        if let Some(to) = to {
                            // 098c `YI`：只切**异队**对象（`if cn[Vv[gX]]!=cn[jI]`）；队友/施法者不受伤。
                            let owner_team = self.players.get(*owner as usize).map(|p| p.team);
                            for j in 0..n {
                                let p = &self.players[j];
                                if !p.alive
                                    || p.id == *owner
                                    || Some(p.id) == anchor_player
                                    || Some(p.team) == owner_team
                                {
                                    continue;
                                }
                                // 098c `YI`：垂直距离 < `Lr=75` 且投影在两端之间的敌人（矩形，**不加目标半径**）。
                                if point_in_chain_beam(p.pos, from, to, Fix64::from_num(CHAIN_BEAM_HALF_WIDTH)) {
                                    dot_events.push((p.id, *beam_dps * dt, Some(*owner)));
                                }
                            }
                        }
                    }
                }
                ProjectileKind::Clone { owner, fire_timer, fire_dmg, .. } => {
                    // 镜像分身：开火倒计时到点 → 朝最近敌人发射一发火球。
                    // 本段是 `&pr.kind` 不可变借用，发射与计时器重置都延后到 2c3 段统一写回。
                    if *fire_timer <= Fix64::ZERO {
                        let oteam = self.players.get(*owner as usize).map(|p| p.team);
                        let mut best: Option<(Fix64, Vec2)> = None;
                        for q in self.players.iter() {
                            if !q.alive || Some(q.team) == oteam {
                                continue;
                            }
                            let ds = (q.pos - pr.pos).length_squared();
                            if best.map(|(b, _)| ds < b).unwrap_or(true) {
                                best = Some((ds, q.pos));
                            }
                        }
                        if let Some((_, tpos)) = best {
                            let dir = (tpos - pr.pos).normalized();
                            // (分身下标, 方向, 伤害) —— 火球与计时器重置在 2c3 段处理。
                            mirror_fire_queue.push((pi, dir, *fire_dmg));
                        }
                    }
                }
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Magma, radius, gx, .. } => {
                    // 岩浆滚石接触（098c OB/VB，B4）：推离 + 「肉饼」减速 ×0.1（1.5s）+ 接触 DoT + 吸收敌方弹体。
                    // 接触 DoT（098c `VB`→buff `rr`：`ZO=.3+.3×Xv`、每 0.25s 一次 → DPS = ZO/0.25 =
                    // 1.5+1.5×level）；与爆炸伤害同为 `3+1.5×level` 的线性族 → 这里取 `gx − 1.5`。
                    // 属于 buff DoT → 走 `dot_events`（不涨 Gn）。
                    let owner = pr.owner;
                    let oteam: Option<u8> = self.players.get(owner as usize).map(|p| p.team);
                    let dps = (*gx - Fix64::from_num(1.5)).max(Fix64::ZERO);
                    for (j, q) in self.players.iter().enumerate() {
                        if !q.alive || Some(q.team) == oteam {
                            continue;
                        }
                        let d = q.pos - pr.pos;
                        let rr = *radius + q.radius;
                        if d.length_squared() <= rr * rr {
                            let dir = if d.length_squared() > Fix64::ZERO { d.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) };
                            dot_events.push((j as u32, dps * dt, Some(owner)));
                            pushes.push((j as u32, dir * Fix64::from_num(300.0), 0.3, false));
                            pancakes.push((j as u32, 1.5, owner));
                        }
                    }
                }
                ProjectileKind::Star { owner, radius, damage_per_sec, heal_per_sec, remaining: _, heal_team } => {
                    // 星域：范围内敌掉血、对施法者回血
                    // （098c `kc` 对**异队**只施加伤害减益 659，**无任何减速**；此前我方多出的
                    //  “减速 45%”在 `kc`/`Lc`/`oR` 全图无出处，已移除。）
                    for j in 0..n {
                        let p = &self.players[j];
                        if !p.alive {
                            continue;
                        }
                        let rr = *radius + p.radius;
                        if (p.pos - pr.pos).length_squared() <= rr * rr
                            && p.id != *owner
                            && Some(p.team) != self.players.get(*owner as usize).map(|o| o.team)
                        {
                            dot_events.push((p.id, *damage_per_sec * dt, Some(*owner)));
                        }
                    }
                    // 力场（B4-Y）：heal_team 时治疗范围内全部队友（否则只奶 owner）
                    if *heal_team {
                        let oteam = self.players.get(*owner as usize).map(|p| p.team);
                        for (j, q) in self.players.iter().enumerate() {
                            if !q.alive || Some(q.team) != oteam {
                                continue;
                            }
                            let rr = *radius + q.radius;
                            if (q.pos - pr.pos).length_squared() <= rr * rr {
                                heals.push((j as u32, *heal_per_sec * dt));
                            }
                        }
                    } else if let Some(o) = self.players.get_mut(*owner as usize) {
                        if o.alive {
                            o.hp = (o.hp + *heal_per_sec * dt).min(o.max_hp);
                        }
                    }
                }
                ProjectileKind::BindLine { bind_time, from, end, .. } => {
                    // 束缚线：起点到终点整条线上的敌人被束缚（禁施法）
                    let mut to_bind: Vec<u32> = Vec::new();
                    for j in 0..n {
                        let p = &self.players[j];
                        if !p.alive {
                            continue;
                        }
                        // 判定余量（旧尺度 0.2 半径 → war3 尺度 ×16，过渡换算见 PORT_098B_DECISIONS.md D4）
                        if point_near_segment(p.pos, *from, *end, p.radius + Fix64::from_num(0.2 * 16.0)) {
                            to_bind.push(p.id);
                        }
                    }
                    let bind_owner_jn = self.players.get(pr.owner as usize).map(|o| o.jn()).unwrap_or(1.0);
                    for id in to_bind {
                        if let Some(pp) = self.players.get_mut(id as usize) {
                            pp.add_debuff(BuffKind::Tied, bind_time.to_num::<f64>(), bind_owner_jn);
                        }
                    }
                }
                ProjectileKind::PushBullet { damage, radius, push_power, push_time, .. } => {
                    // 撞击迟缓弹：命中最近玩家 → 伤害 + 沿弹-目标方向强推 push_time
                    if let Some((victim, dd)) = nearest_hit(&self.players, pr.pos, pr.owner, *radius) {
                        pr.alive = false;
                        events.push((victim, *damage, Some(pr.owner)));
                        if dd.length_squared() > Fix64::ZERO {
                            pushes.push((victim, dd.normalized() * *push_power, push_time.to_num::<f64>(), false));
                        }
                    }
                }
                ProjectileKind::W098b { proj, vel, radius, gx, kb_ji, ignite, blast, target, speed, on_hit, debuff_dur, lightning_dmg, weaken_armed, blast_dmg, blast_floor, is_fireball, class, direct_dmg, life, remaining, col_mask, s009_role, .. } => {
                    // 098b 弹体命中：KI/FI 结算（PORT_098B_DECISIONS.md D3/M1）——
                    // FI 伤害 = gx × Gn[攻] × hn[守]（M1 Gn/hn=1，框架位预留）；
                    // KI 击退初速 = (100+目标魔法) × gx × kb_ji（动态，D9），方向沿弹-目标连线。
                    // Bounce 命中判定排除上一跳受害者（target）——重定向瞬间还贴着旧目标，
                    // 不排除会每帧重复结算同一目标刷伤害。
                    
                    // 098c 回旋镖：**命中敌人即结算**（`Sb`：`mI(…,6.4+0.8×等级,…)`，L1=7.2），
                    // 结算后弹开并转入「飞回施法者」状态（`sb`→`Tb`），**之后不再造成伤害**。
                    // 证据：`Ub` 里 `hv[nb]=Ni=Condition(Sb)`；`Sb` 的 `6.4+0.8*Xv[nr]` 与 tooltip 7.2/8.0/… 完全吻合。
                    // （此前误把它写成“飞行不结算 + 回程 210 AOE”——那是陨石 `oB`/`Zb` 的公式，已纠正。）
                    let hit = if let Some(sweep) = fireball_sweeps[pi] {
                        match sweep.contact {
                            Some(StraightContact::Player(id, normal)) => Some((id, normal)),
                            _ => None,
                        }
                    } else if *col_mask & W098B_COL_UNIT == 0 {
                        // 逐弹掩码未含单位碰撞（098c `Av[+1]==false`）→ 不命中单位（如 S009 A 碎片）。
                        None
                    } else if *proj == crate::skill::W098bProjKind::Boomerang {
                        // 098c：回旋镖的碰撞处理器 `hv=Ni=Condition(Sb)` **从不被清除**
                        //（`sb()` 只清 `U/w/ev/Gv` 并换 `jv=Tb`）→ **命中后不消失、回家路上还能再命中**，
                        // 每次命中都重新结算伤害 + 弹开 + 重新追施法者。
                        nearest_hit(&self.players, pr.pos, pr.owner, *radius)
                    } else if *on_hit == crate::skill::W098bOnHit::CarrySelf {
                        // 搬运弹体（S013B `pB`）：**不碰术士**（`Av[+1]=false`）→ 飞抵落点后传送施法者；
                        // 但 `Av[+3]=true` → 撞 class-3 障碍（柱子）会互换（见撞柱分支）。
                        None
                    } else if *on_hit == crate::skill::W098bOnHit::DrainSlow {
                        // S014A 汲取·减速（`vc`）：生成时 `Nv[Nb]=true`、`bv` 默认 false →
                        // **可命中任意队伍（但排除施法者本人）**（`vc` 按 `cn[Vv[Vr]]==cn[...]` 分友/敌两支）。
                        nearest_hit_any(&self.players, pr.pos, pr.owner, *radius)
                    } else if *proj == crate::skill::W098bProjKind::Homing {
                        // S003 追踪弹：`Nv=true` 且 `bv=true` → **同队与施法者本人都能撞**（098c 碰撞条件
                        // `(Vv[fA]!=Vv[gX] or (bv[gX] and nv[fA]==1) or (bv[fA] and nv[gX]==1)) and (... or (Nv[gX] and Nv[fA]))`）。
                        nearest_hit_any_incl_owner(&self.players, pr.pos, pr.owner, *radius)
                    } else if *on_hit == crate::skill::W098bOnHit::Weaken {
                        // S014B 汲取·削弱（`oc`）：`Nv`/`bv` 初始 **false** → 首段只能碰敌人（同队碰撞被 `Nv` 挡住）；
                        // 首段到期 `ic` 置位后（= 我们的 `weaken_armed`）→ **连友军与施法者本人都能碰**。
                        if *weaken_armed {
                            nearest_hit_any_incl_owner(&self.players, pr.pos, pr.owner, *radius)
                        } else {
                            nearest_hit(&self.players, pr.pos, pr.owner, *radius)
                        }
                    } else if *on_hit == crate::skill::W098bOnHit::DrainOrb
                        || *on_hit == crate::skill::W098bOnHit::SoulReturn
                    {
                        None // 回血球 / 回飞的魂不与任何人碰撞（抵达施法者由运动分支持）
                    } else if *proj == crate::skill::W098bProjKind::Bounce {
                        // 首跳：只打敌人（`Nv/bv` 默认 false）；首跳后 `gc` 置 `Nv=bv=true`
                        // → 之后可命中同队与施法者自己（排除上一跳目标）。
                        match *target {
                            Some(last) => nearest_hit_any_opt_skip(&self.players, pr.pos, pr.owner, *radius, true, Some(last)),
                            None => nearest_hit(&self.players, pr.pos, pr.owner, *radius),
                        }
                    } else if *on_hit == crate::skill::W098bOnHit::RedChain
                        || *on_hit == crate::skill::W098bOnHit::ChainPull
                    {
                        // 链弹可命中**任意术士（含队友）**：098c 碰撞过滤 `(cn!=cn) or (Nv[gX] and Nv[fA])`
                        // （术士 `Nv=true`，raw 2712/4389）；蓝链/红链命中回调都只建立链接（`Sc`/`sc`）。
                        nearest_hit_any(&self.players, pr.pos, pr.owner, *radius)
                    } else {
                        nearest_hit(&self.players, pr.pos, pr.owner, *radius)
                    };
                    if let Some((victim, dd)) = hit {
                        #[cfg(feature = "combat-trace")]
                        if *is_fireball {
                            self.combat_events.push(CombatEvent::Trace { kind: "fireball_contact", source: Some(pr.owner), subject: victim, hp_after: None });
                        }
                        // S005 反射盾（098c `fC` 15054）：命中**带盾**目标且弹体类别可反射 →
                        // 反弹（延迟到 2c2b 应用：镜面反射 + 推出重叠 + 按类别改归属），本帧不结算伤害/爆炸。
                        // 排除：`Ev==9`（S009 分裂）/`Ev==na`（S018 等）→ 不反射；回血球 `Inert` 本就不会碰撞。
                        if fireball_sweeps[pi].is_none()
                            && self.players[victim as usize].shield()
                            && !matches!(*class, ProjClass::NoReflect | ProjClass::Inert)
                        {
                            reflect_projs.push((pi, victim, dd));
                            continue;
                        }
                        // ── S003 追踪弹特例（098c `lb` 10961 / `kb` 10941）─────────────────────────
                        // `Nv[Nb]=true` **且** `bv[Nb]=true` → 可撞同队、也可撞自己（施法者）；
                        // 命中术士时本体**不直伤**，而是 AoE；伤害随飞行时间增长：
                        // `Kb = 总寿命-2.25-剩余`，`kb = (6+L) + 2.5*Kb/2.25`（Kb>0 时）——我们的 `gx` 即 `6+L`。
                        let homing = *proj == crate::skill::W098bProjKind::Homing;
                        // 098c `lb`：命中**队友（同队异主）**时两分支都不入 ⇒ 无效果且**不销毁**（穿过）。
                        let mut homing_keep = false;
                        let hit_dmg = if homing {
                            homing_missile_damage(*gx, *life, *remaining)
                        } else {
                            // S009 父弹直伤固定 3（`direct_dmg`），碎片用分级 `gx`。
                            direct_dmg.unwrap_or(*gx)
                        };
                        // 回旋镖命中：结算后弹开 + 重新追施法者（098c `Sb`→`sb`）→ 记录到延迟队列（借用冲突）。
                        // 注意：每命中一次都会重施弹开与 Homing（多次命中 → 多次结算）。
                        if *proj == crate::skill::W098bProjKind::Boomerang {
                            bob_home.push((pi, victim));
                        }
                        // 锁链的伤害走 Tether 的 `damage_per_sec`——098c `hI(nr,Vr,.2×Yr)` 在 `if je` 内（**每 0.18s** 一次），
                        // 故 def 存**每秒** DPS `.2×Yr/0.18`；命中本身**不**结算直伤（`Sc`/`sc` 只建链接）。
                        let is_chain = *on_hit == crate::skill::W098bOnHit::ChainPull
                            || *on_hit == crate::skill::W098bOnHit::RedChain;
                        // 汲取（S014）：命中**友军**时不是伤害而是“支援”（移速/输出增益 + 治疗）→ 跳过通用伤害。
                        let same_team = self.players.get(pr.owner as usize).map(|p| p.team)
                            == self.players.get(victim as usize).map(|p| p.team);
                        let is_ally_support = same_team
                            && (*on_hit == crate::skill::W098bOnHit::DrainSlow
                                || *on_hit == crate::skill::W098bOnHit::Weaken);
                        // 只有 S014B（削弱）命中友军才**不销毁**弹体：098c `oc` 友军分支没有 `IA(nr)`，
                        // 而是续命 + 转向最近敌人继续飞；`vc`（A 形态）的 `IA(nr)` 在 `if nv[Vr]==1` 块**末尾**
                        // （敌/友分支共用）→ A 命中友军同样销毁。
                        let weaken_ally_keep =
                            same_team && *on_hit == crate::skill::W098bOnHit::Weaken;
                        // R7 复核⑥（098c `gc`）：弹跳弹仅 `cn[Vv[nr]]!=cn[Vv[Vr]]`（**异队**）才 `mI/MI`；
                        // 命中同队/自己只弹跳 + 衰减 gv，**不伤害也不击退**。
                        // `gv` 的下限为 0.2，对应初始伤害（blast_dmg）的 20%。
                        let bounce_floor = (*proj == crate::skill::W098bProjKind::Bounce)
                            .then(|| *blast_dmg * Fix64::from_num(0.2));
                        let bounce_same_team = bounce_floor.is_some() && same_team;
                        let standard_hit = !is_chain && !is_ally_support && !homing && !bounce_same_team;
                        // 098c `gc`：到下限且剩余寿命 > 0.75 秒时只推，不为本次命中入伤害队列。
                        let push_only = bounce_floor.is_some_and(|floor| *gx <= floor)
                            && *remaining > Fix64::from_num(0.75);
                        if standard_hit && !push_only {
                            events.push((victim, hit_dmg, Some(pr.owner)));
                        }
                        // 守护之盾充能（098c ib/ab/Eb）：火球命中敌人 → Ha 点亮（GX 设充能灯 1）。
                        // 火球指纹 = Straight + Ki + 有点燃（法杖/精通爆炸变体同样充能）。
                        // 098c `ib`/`ab`/`Eb`：火球命中**任何活术士**（不分敌我）→ 给施法者的守护之盾充能
                        //（`if nv[Vr]==1 then if iV[17+24*Vv[nr]] then Ha[Vv[nr]]=true`）。
                        if *is_fireball {
                            if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                if o.item_fx.aegis {
                                    o.aegis_charged = true;
                                }
                            }
                        }
                        // 锁链（蓝链拉目标 / 红链拉施法者）以拉拽为主：跳过 KI 击退
                        //（击退 700 位移会盖过 300 的拉拽）；汲取命中**友军**时 098c `vc`/`oc` 友军分支
                        // 根本没有 `mI`（只有治疗/增益）→ 不产生击退。
                        if standard_hit && dd.length_squared() > Fix64::ZERO {
                            let vmana = self.players[victim as usize].mana;
                            let atk_gn = self.players.get(pr.owner as usize).map(|a| a.gn_factor()).unwrap_or(1.0);
                            let vic_hn = self.players[victim as usize].dmg_taken_mult;
                            let kb = warlock_ki_knockback(vmana, hit_dmg, *kb_ji, atk_gn, vic_hn);
                            pushes.push((victim, dd.normalized() * kb, W098B_KB_TIME, true));
                        }
                        if let Some(total) = ignite {
                            ignites.push((pr.owner, pr.pos, *total, (*debuff_dur).max(Fix64::from_num(W098B_IGNITE_SECONDS))));
                        }
                        if homing {
                            // S003 追踪（098c `lb`）：命中后按 **主/队** 分派（命中集含自己/队友）。
                            let owner_team = self.players.get(pr.owner as usize).map(|p| p.team);
                            let victim_team = self.players.get(victim as usize).map(|p| p.team);
                            if victim_team != owner_team {
                                // **异队**：直伤 `kb(nr)` + 击退 `.95`。
                                events.push((victim, hit_dmg, Some(pr.owner)));
                                if dd.length_squared() > Fix64::ZERO {
                                    let vmana = self.players[victim as usize].mana;
                                    let atk_gn = self.players.get(pr.owner as usize).map(|a| a.gn_factor()).unwrap_or(1.0);
                                    let vic_hn = self.players[victim as usize].dmg_taken_mult;
                                    let kb = warlock_ki_knockback(vmana, hit_dmg, Fix64::from_num(0.95), atk_gn, vic_hn);
                                    pushes.push((victim, dd.normalized() * kb, W098B_KB_TIME, true));
                                }
                                // 098c `Lb`（S003 的 `Jv` 销毁回调）：`if xi>0 then SI(nr,7.+1.*Xv[nr],1)`
                                //   ⇒ 命中（`IA` 销毁）时在命中点 AoE（半径 `160(1+.12xi)`、kb 1、地板 `.15xi`）；
                                //   `lb` 已置 `Iv[nr]` ⇒ **排除直击者**。§21.2⑥
                                let xi = self.players.get(pr.owner as usize).map(|p| p.mastery[1] as f64).unwrap_or(0.0);
                                if xi > 0.0 {
                                    let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                                    expiry_blasts.push((
                                        pr.owner,
                                        pr.pos,
                                        radius,
                                        *gx + Fix64::ONE,
                                        Fix64::ONE,
                                        Fix64::from_num(0.15 * xi),
                                        Some(victim),
                                    ));
                                }
                            } else if victim == pr.owner {
                                // **自撞（同主）**：AoE + 移速。
                                // `Hr`（硬体/冲刺）→ `TI(...,1,...)`（kb 1、半径 ×.45/.39）+ 自 **+100** 移速 4s + 停冲刺；
                                // 非 `Hr` → `tI(...,1.3,...)`（kb `kb_ji`、半径 ×.39）+ 自 **+50** 移速 4s。
                                if let Some(br) = blast {
                                    let burning = self.players[victim as usize].burning;
                                    let r = if burning { *br * Fix64::from_num(0.45 / 0.39) } else { *br };
                                    let aoe_kb = if burning { Fix64::ONE } else { *kb_ji };
                                    expiry_blasts.push((pr.owner, pr.pos, r, hit_dmg, aoe_kb, *blast_floor, None));
                                    if burning {
                                        speed_steals.push((pr.owner, 100.0, 4.0, pr.owner));
                                        homing_burnouts.push(pr.owner);
                                    } else {
                                        let dur = 4.0 * debuff_dur.to_num::<f64>().max(1.0);
                                        speed_steals.push((pr.owner, 50.0, dur, pr.owner));
                                    }
                                }
                            } else {
                                // **队友（同队异主）**：098c `lb` 两分支都不入 ⇒ 无效果**且不销毁**（穿过）。
                                homing_keep = true;
                            }
                        } else if let Some(br) = blast {
                            // 098c：爆炸写在 `Jv`（销毁回调）→ **被打掉时必炸**（命中单位/弹体/柱子都会 `IA→Jv`），
                            // 半径 `160×(1+.12xi)`、伤害 `blast_dmg`、衰减地板 `blast_floor`。
                            // （陨石 S008A 不走 W098b 路径，而是 `DelayedBlast`；岩浆 S008B 的炸在 `Gv`。）
                            // 098c：`ib`/`Bb`/`Sb` 命中时把直击者加入 `Iv` 位集 → `Xb`/`Lb` 的 `SI`→`pI` **跳过直击者**（§21.1）。
                            expiry_blasts.push((pr.owner, pr.pos, *br, *blast_dmg, *kb_ji, *blast_floor, Some(victim)));
                        }
                        // on_hit 命中副作用（M2 批次C）：S017 残废 / S019 拉拽（KI 伤害照常）。
                        match on_hit {
                            crate::skill::W098bOnHit::Ki => {}
                            crate::skill::W098bOnHit::Phoenix => {
                                // 098c sB/QB: each hit adds its base damage to ai independently.
                                let source_jn = self.players.get(pr.owner as usize).map_or(1.0, Player::jn);
                                let target_jn = self.players[victim as usize].jn();
                                let duration = Fix64::from_num(6) * Fix64::from_num(source_jn)
                                    / Fix64::from_num(target_jn);
                                phoenix_marks.push((victim, PhoenixMark {
                                    amount: *gx,
                                    expires_at: self.time + duration,
                                }));
                            }
                            crate::skill::W098bOnHit::StarField => {} // S018B 力场弹：命中无副作用，到点生成力场
                            crate::skill::W098bOnHit::Scorched => {
                                // 陨石灼烧「烤肉饼」（D7）：输出 ×0.1 + 禁疗，时长 = growth.duration（4s）。
                                debuffs_scorched.push((victim, debuff_dur.to_num::<f64>(), pr.owner));
                            }
                            crate::skill::W098bOnHit::Cripple => {
                                // S017 禁锢·缠绕（098c `eC`）：直中目标 `yc`（禁锢=Tied，**无伤害**）。
                                // 若 `xi>0`（远程精通）→ 命中点 AoE：对**非友军**（除直中目标外）半径
                                // `$AA*sqrt(1+.3xi)` = `170*sqrt(1+.3xi)` 内全部 `yc`。时长 `(4+.25L)*jn攻/jn受`。
                                let dur = debuff_dur.to_num::<f64>();
                                debuffs.push((victim, dur, pr.owner));
                                let xi = self.players.get(pr.owner as usize).map(|o| o.mastery[1] as f64).unwrap_or(0.0);
                                if xi > 0.0 {
                                    let radius = Fix64::from_num(170.0 * (1.0 + 0.3 * xi).sqrt());
                                    let owner_team = self.players.get(pr.owner as usize).map(|o| o.team);
                                    let mut extra: Vec<u32> = Vec::new();
                                    for q in self.players.iter() {
                                        if !q.alive || q.id == victim || Some(q.team) == owner_team {
                                            continue;
                                        }
                                        if (q.pos - pr.pos).length_squared() <= radius * radius {
                                            extra.push(q.id);
                                        }
                                    }
                                    for v in extra {
                                        debuffs.push((v, dur, pr.owner));
                                    }
                                }
                            }
                            crate::skill::W098bOnHit::ChainPull => {
                                // 锁链·钩引（蓝链）：命中术士 → 锚定它并把目标拉向施法者（098c `DA` 4312）；
                                // 命中柱子走撞柱分支（拉施法者向柱子，4321）。
                                // 098c 链**无 Tied**；伤害 `0.2+0.2(L-1)`/0.18s 仅敌方（伤害分支按队伍判定）。
                                // 镜像分身无敌窗口：否决锁链（文档「否决锁链和负面效果」）。
                                if !self.players[victim as usize].mirror_immune() {
                                    tether_spawns.push(Projectile {
                                        owner: pr.owner,
                                        kind: ProjectileKind::Tether {
                                            owner: pr.owner,
                                            anchor: TetherAnchor::Player(victim),
                                            damage_per_sec: *gx,
                                            beam_dps: Fix64::ZERO,
                                            pull: TetherPull::TargetToOwner,
                                            remaining: None, // 无定时：仅靠 ≤89 或手动 Release 断
                                            beam: false,
                                            red: false,
                                        },
                                        pos: pr.pos,
                                        alive: true,
                                    });
                                }
                            }
                            crate::skill::W098bOnHit::DrainSlow => {
                                // S014A 汲取（098c `vc`）：
                                //  敌 → 移速 **−70**（`Kr`；`hR/gR` 是移速；`(3+L)×jn` 秒后 `YB` 归还）
                                //      + 真伤 `5+L`（走通用 events） + **回血球**（飞回施法者、64 内治疗）
                                //  友 → 移速 **+70** + 治疗 `5+L`
                                let dur = debuff_dur.to_num::<f64>();
                                if same_team {
                                    speed_steals.push((victim, SPEED_DRAIN, dur, pr.owner));
                                    heals.push((victim, *gx)); // 友军治疗量 = 5+L = gx
                                } else {
                                    speed_steals.push((victim, -SPEED_DRAIN, dur, pr.owner));
                                    // 回血球带回的治疗量 = `ZO×Gn[攻]×hn[受]×(1+.08×vi[攻])`
                                    let gn = self.players.get(pr.owner as usize).map(|o| o.gn_factor()).unwrap_or(1.0);
                                    let hn = self.players.get(victim as usize).map(|v| v.dmg_taken_mult).unwrap_or(1.0);
                                    let vi = self.players.get(pr.owner as usize).map(|o| o.mastery[0] as f64).unwrap_or(0.0);
                                    drain_orbs.push((pr.owner, pr.pos, *gx * Fix64::from_num(gn * hn * (1.0 + 0.08 * vi))));
                                }
                            }
                            crate::skill::W098bOnHit::Weaken => {
                                // S014B 汲取·削弱（098c `oc` 13048）：
                                //  敌 → `Gn ×0.5`（时长 `(6+1.5L)×jn[攻]/jn[受]`）+ 真伤 `4+L` + 回血球；弹体销毁
                                //  友（含施法者本人）→ `Gn ×1.1` + **转向最近的敌方对象**（600/s 瞬转）继续飞，
                                //    并把 `bv/Nv` 清回 false（`oc`：`set bv[nr]=false` / `set Nv[nr]=false`）→ 每 cast 只增益一次。
                                let dur = debuff_dur.to_num::<f64>();
                                if same_team {
                                    gn_mults.push((victim, 1.1, dur, pr.owner));
                                    // 098c `oc` 友军分支：`set ev[nr]=(1+.1*ei[Vv[nr]])` → 续命并转向最近的**敌方**对象。
                                    let ei = self.players.get(pr.owner as usize).map(|o| o.mastery[2] as f64).unwrap_or(0.0);
                                    re_aims.push((pi, victim, REEAIM_SPEED, REEAIM_LIFE * (1.0 + 0.1 * ei), true));
                                    // 本段是 `&pr.kind` 不可变借用 → `bv/Nv=false` 延后到 2c 段写回。
                                    weaken_disarm.push(pi);
                                } else {
                                    gn_mults.push((victim, 0.5, dur, pr.owner));
                                    let gn = self.players.get(pr.owner as usize).map(|o| o.gn_factor()).unwrap_or(1.0);
                                    let hn = self.players.get(victim as usize).map(|v| v.dmg_taken_mult).unwrap_or(1.0);
                                    let vi = self.players.get(pr.owner as usize).map(|o| o.mastery[0] as f64).unwrap_or(0.0);
                                    drain_orbs.push((pr.owner, pr.pos, *gx * Fix64::from_num(gn * hn * (1.0 + 0.08 * vi))));
                                }
                            }
                            crate::skill::W098bOnHit::DrainOrb => {
                                // 回血球不走“命中”逻辑（抵达施法者由运动分支处理）。
                            }
                            crate::skill::W098bOnHit::SoulReturn => {
                                // 回飞的魂不参与命中（抵达施法者由运动分支处理）。
                            }
                            crate::skill::W098bOnHit::Recharge => {
                                // 弹跳弹·充能（098c `dc` 13679）：命中**任意术士**后，在命中点生成一枚「魂」；
                                // 魂回飞到施法者**距 64 内**才清 `S016` 冷却（`cc`→`Nc`）——不是命中瞬间清。
                                let hit_pos = self.players.get(victim as usize).map(|p| p.pos).unwrap_or(pr.pos);
                                recharge_souls.push((pr.owner, hit_pos));
                            }
                            crate::skill::W098bOnHit::RedChain => {
                                // 锁链·红链/诱导：命中**敌人** → 拉施法者向敌人（098c `DA` 4298，**无 YI**）；
                                // 命中**队友** → `YI` 沿线切割 + 施法者 +100 移速 4s（`sc` 7260）+ `4.5×jn` 定时断（7265）。
                                // 命中柱子走撞柱分支。
                                // 镜像分身无敌窗口：否决锁链。
                                if !self.players[victim as usize].mirror_immune() {
                                    let same_team = self.players.get(pr.owner as usize).map(|p| p.team)
                                        == self.players.get(victim as usize).map(|p| p.team);
                                    let (pull, beam, beam_dps, remaining) = if same_team {
                                        let jn = self.players.get(pr.owner as usize).map(|p| p.jn()).unwrap_or(1.0);
                                        (
                                            TetherPull::None,
                                            true,
                                            *lightning_dmg / Fix64::from_num(0.18), // `YI` `.7+.3×Yr`/0.18s
                                            Some(Fix64::from_num(4.5 * jn)),
                                        )
                                    } else {
                                        (TetherPull::OwnerToAnchor, false, Fix64::ZERO, None)
                                    };
                                    tether_spawns.push(Projectile {
                                        owner: pr.owner,
                                        kind: ProjectileKind::Tether {
                                            owner: pr.owner,
                                            anchor: TetherAnchor::Player(victim),
                                            damage_per_sec: *gx,
                                            beam_dps,
                                            pull,
                                            remaining,
                                            beam,
                                            red: true,
                                        },
                                        pos: pr.pos,
                                        alive: true,
                                    });
                                    if same_team {
                                        // 098c `sc`：`gR(caster, hR+100)`（`mr`=100），固定 4s 后 `pc` 还原。
                                        if let Some(o) = self.players.get_mut(pr.owner as usize) {
                                            o.add_buff_fixed(BuffKind::ChainSpeed(100.0), 4.0);
                                        }
                                    }
                                }
                            }
                            crate::skill::W098bOnHit::Silence => {
                                // 禁锢·沉默（098c CC，B4-Y）：禁施法（可移动）。
                                silences.push((victim, debuff_dur.to_num::<f64>(), pr.owner));
                                silence_src.push((pr.owner, victim));
                            }
                            crate::skill::W098bOnHit::SwapTarget => {
                                // S013A 换位（098c `MB`，`Av[+1]=true` → 可命中术士）：命中敌人→互换位置。
                                // （`CarrySelf` 已在命中检测处被排除——B 形态穿术士。）
                                let a = pr.owner as usize;
                                let b = victim as usize;
                                if a != b {
                                    let pa = self.players[a].pos;
                                    let pb = self.players[b].pos;
                                    self.players[a].pos = pb;
                                    self.players[b].pos = pa;
                                }
                            }
                            crate::skill::W098bOnHit::CarrySelf => {
                                // 预留：B 形态不碰术士（命中检测已返回 `None`），故不会走到这里。
                            }
                            crate::skill::W098bOnHit::TwinSilence => {
                                // S017B 双生弹只与弹体碰（`col_mask=MISSILE`）→ 不会走到单位命中；
                                // 线段沉默由到期或弹体碰撞触发。
                                let _ = victim;
                            }

                        }
                        // （098c 回旋镖飞行中不命中、不转回程：回程由运动学前向归零触发、到位时 AOE 结算。）
                        // Bounce（S016 弹跳弹，098c A 形态 = `Gc` 13896 + `gc` 13833 + `Jv=Fc`）：
                        // · 衰减 **×0.75**（代码真值；tooltip 写 20% 但 `set gv[nr]=.75*gv[nr]`），下限 0.2；
                        // · **到下限后**（`gv<=.2`）若弹体还剩 >0.75s 寿命 → 只 `MI`（**不伤只推**）；
                        // · 首次命中后 `Nv=bv=true` → 之后的跳可以命中同队甚至施法者自己；
                        // · 重定向到全场最近的非 owner、非上一跳目标（`Fc` 排除 `Fv[nr]`）；无新目标才消失。
                        if let Some(floor) = bounce_floor {
                            let new_gx = (*gx * Fix64::from_num(0.75)).max(floor);
                            // 098c：`gc` 先 `set Fv[nr]=Vr`（**当前**受害者）再 `IA`→`Fc`，`Fc` 排除的正是
                            //   **当前**受害者（不是上一跳的那个）⇒ `skip_id` 必须用 `victim`。
                            //   （此前用 `*target`=上一跳受害者是错误建模：命中第三着时排除错人。）
                            let skip_id = victim;
                            // 098c `Fc`(13764)：重定向目标 = 全场最近的 `gX != Fv[nr]`（**仅**排除当前受害者）。
                            //   **不排除 owner**——`gc` 命中异队后置 `Nv/bv=true`，且英雄单位 `FR` 带 `Nv=true`
                            //   （碰撞过滤 4388 同 owner 需 `bv[gX] and nv[fA]==1` **且** `Nv[gX] and Nv[fA]`）
                            //   ⇒ 弹体（含首跳后）可回到施法者自己（同队不伤，仅弹跳）。旧实现首跳额外排除 owner，已移除。
                            let mut best: Option<(Fix64, u32)> = None;
                            for q in self.players.iter() {
                                if !q.alive || q.id == skip_id {
                                    continue;
                                }
                                let ds = (q.pos - pr.pos).length_squared();
                                if best.map(|(b, _)| ds < b).unwrap_or(true) {
                                    best = Some((ds, q.id));
                                }
                            }
                            if let Some((_, nid)) = best {
                                let ndd = self.players[nid as usize].pos - pr.pos;
                                    if ndd.length_squared() > Fix64::ZERO {
                                        // 098c `Fc`(13764)：用**提前量**解算朝新目标的速度：
                                        //   `dir` = 弹→目标单位向量；`tvel` = 目标当前速度；
                                        //   `cross = tvel.x*dir.y + tvel.y*dir.x`（照搬 098c 的叉项写法）；
                                        //   `disc = speed² - cross²`；若 `disc>=0`：
                                        //     `lead = √disc - tvel·dir`，`vel = tvel + lead*dir`（模长 = speed）；
                                        //   否则回退为直瞄（`CO(nr,900*.03,…)`）。
                                        // 这样移动中的目标也能被拦截（旧实现是直瞄当前位置）。
                                        let dir = ndd.normalized();
                                        let tvel = player_velocity(&self.players[nid as usize]);
                                        let cross = tvel.x * dir.y + tvel.y * dir.x;
                                        let disc = *speed * *speed - cross * cross;
                                        let new_vel = if disc >= Fix64::ZERO {
                                            let lead = disc.sqrt() - tvel.dot(dir);
                                            tvel + dir * lead
                                        } else {
                                            dir * *speed
                                        };
                                        bounce_redirs.push((pi, victim, new_gx, new_vel));
                                        // 不置 alive=false：继续飞向下一目标
                                    } else {
                                        pr.alive = false;
                                    }
                            }
                            // 差异2（2026-10-11 对齐）：098c `Fc` 即使 **找不到新目标（`zO=0`）也不销毁弹体**
                            //   ——只是把 `ev` 重置、弹体继续飞，**靠单跳寿命到期才消失**（`Gv==null` → 普通 `iO`）。
                            //   旧实现直接 `alive=false`，已改为**不销毁**（继续飞、`remaining` 自然归零）。
                            //   （实局中 `Fc` 总能把施法者当作 `!=Fv[nr]` 的目标，`zO=0` 几乎不可达。）
                        } else if *proj != crate::skill::W098bProjKind::Boomerang && !weaken_ally_keep && !homing_keep {
                            // S014B 命中**友军**（098c `oc` 友军分支）**不销毁**弹体：改为增益 + 转向最近的敌人继续飞；
                            // 其余情形（含 S014A 命中友军、S014B 命中敌人）都在 `vc`/`oc` 末尾 `IA(nr)` 销毁。
                            // S003 命中**队友**（`homing_keep`）同样不销毁（098c `lb` 两分支都不入）。
                            // 098c `gB`（S009 目标形态父弹的**销毁回调**，`Jv=Yi`）：命中单位 → `FB`→`IA`→`Jv=gB`
                            //   = `if xi>0 then SI(nr,5,.8)`@命中点 + **`dB` 生成 1 个碎片**（沿当前速度）
                            //（到点 `DB` 只 `dB`，见上方 expiry 分支）。`Iv` 已含直击者 ⇒ 该 AoE 排除直击者。
                            if *s009_role == S009_ROLE_A_PARENT {
                                let o = pr.owner;
                                let xi = self.players.get(o as usize).map(|p| p.mastery[1] as f64).unwrap_or(0.0);
                                if xi > 0.0 {
                                    let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                                    expiry_blasts.push((o, pr.pos, radius, Fix64::from_num(5.0), Fix64::from_num(0.8), Fix64::from_num(0.15 * xi), Some(victim)));
                                }
                                let dirv = if vel.length_squared() > Fix64::ZERO { vel.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) };
                                fragment_spawns.push((o, pr.pos, dirv * Fix64::from_num(250.0), *gx, *kb_ji));
                            }
                            pr.alive = false;
                        }
                    }
                }
                ProjectileKind::Gravity { radius, damage_per_sec, .. } => {
                    // 黑洞（A 形态）：伤害半径比拉拽半径小（098c `hc`：`Rr<75000`≈274²；拉拽为 600²）。
                    // `damage_per_sec` 已是每秒 DPS（每 tick 0.1+0.2×等级 ÷ **0.18**（`je` 每 6 帧）换算，见 skill.rs）。
                    let owner = pr.owner;
                    let oteam = self.players.get(owner as usize).map(|p| p.team);
                    let dmg_r = (*radius).min(Fix64::from_num(DARK_MATTER_DAMAGE_RADIUS));
                    for j in 0..n {
                        let p = &self.players[j];
                        if !p.alive || Some(p.team) == oteam {
                            continue;
                        }
                        let rr = dmg_r + p.radius;
                        if (p.pos - pr.pos).length_squared() <= rr * rr {
                            dot_events.push((p.id, *damage_per_sec * dt, Some(owner)));
                        }
                    }
                }
                ProjectileKind::Rock { .. } | ProjectileKind::Decoy { .. } | ProjectileKind::ScatterLine { .. } | ProjectileKind::Chain { .. } | ProjectileKind::Returner { .. } | ProjectileKind::DelayedBlast { .. } => {}
            }
        }

        // 2b) 应用反弹护盾对直射弹的反射（改方向 + 改归属，不消耗、不伤害）。
        // 098c `fC`(15054)：`cO=(Q[Vr]*dx+S[Vr]*dy)*2; Q[Vr]-=cO*dx` = `v' = v − 2(v·n)n`
        // （n = 弹→盾单位向量）→ 复用一个纯函数 `fix::bounce_off(v, n, 1)`。
        // 旧实现用 `mirror_by`（数学相反）：正面击中时弹体原速穿盾，是 bug。
        // 随后 `if nv[Vr]!=1 and ... then Vv[Vr]=Vv[nr]` → 反弹后弹体归属改为盾主。
        for (pi, shield_owner, normal) in reflect_bullets {
            let sp = self.players[shield_owner as usize].pos;
            let (new_dir, proj_r) = match &ps[pi].kind {
                ProjectileKind::Bullet { dir, radius, .. } => {
                    (crate::fix::bounce_off(*dir, normal, Fix64::ONE), *radius)
                }
                _ => continue,
            };
            if let ProjectileKind::Bullet { dir, .. } = &mut ps[pi].kind {
                *dir = new_dir;
            }
            // 推出重叠（098c `K[Vr]=K[nr]-r*dx`）：把弹体放回盾面外，避免下一帧贴着盾再触发。
            let n = normal.normalized();
            let r = self.players[shield_owner as usize].radius + proj_r;
            ps[pi].pos = sp - n * r;
            ps[pi].owner = shield_owner;
        }

        // 2b2) 应用 098b on_hit 控制效果（Tied debuff / 拉向施法者 / 灼烧 Scorched）。
        for (vid, dur, owner) in debuffs_scorched {
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(vid as usize) {
                if p.alive && !p.mirror_immune() {
                    p.add_debuff(BuffKind::Scorched, dur, ojn);
                }
            }
        }
        for (vid, dur, owner) in debuffs {
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(vid as usize) {
                if p.alive && !p.mirror_immune() {
                    p.add_debuff(BuffKind::Tied, dur, ojn);
                }
            }
        }
        // 2b3) 弹体互撞（098c `Av`/`hv` 简化版）：不同队伍的飞行弹体相撞 → 互毁。
        // 回旋镖不与同类互撞（098c `Ub` 只开 1/3 类）；岩浆走 magma_absorb，已排除。
        for (sweep, projectile) in fireball_sweeps.iter().zip(&mut ps) {
            if sweep.is_some() && matches!(projectile.kind,
                ProjectileKind::W098b { remaining, .. } if remaining == Fix64::ZERO
            ) {
                projectile.alive = false;
            }
        }
        {
            let n_proj = ps.len();
            let mut contacts = Vec::new();
            for i in 0..n_proj {
                if !ps[i].alive {
                    continue;
                }
                let Some((ci, fi)) = ps[i].kind.missile_collision() else {
                    continue;
                };
                let ri = ps[i].kind.missile_radius();
                for j in (i + 1)..n_proj {
                    if !ps[j].alive {
                        continue;
                    }
                    // The straight fireball pair already competed with both world contacts.
                    if fireball_sweeps[i].is_some() && fireball_sweeps[j].is_some() {
                        continue;
                    }
                    let Some((cj, fj)) = ps[j].kind.missile_collision() else {
                        continue;
                    };
                    if ps[i].owner == ps[j].owner {
                        continue;
                    }
                    let ti = self.players.get(ps[i].owner as usize).map(|p| p.team);
                    let tj = self.players.get(ps[j].owner as usize).map(|p| p.team);
                    if ti.is_some() && ti == tj {
                        continue;
                    }
                    if fi & (1 << (cj - 1)) == 0 || fj & (1 << (ci - 1)) == 0 {
                        continue;
                    }
                    let rj = ps[j].kind.missile_radius();
                    let rr = ri + rj;
                    if (ps[j].pos - ps[i].pos).length_squared() <= rr * rr {
                        contacts.push((i, j));
                    }
                }
            }

            for (i, j) in contacts {
                if !ps[i].alive || !ps[j].alive {
                    continue;
                }
                // An earlier CarrySelf contact may have moved one of these projectiles.
                let reach = ps[i].kind.missile_radius() + ps[j].kind.missile_radius();
                if (ps[j].pos - ps[i].pos).length_squared() > reach * reach {
                    continue;
                }
                if [(i, j), (j, i)].into_iter().any(|(carrier, target)| {
                    let kind = &ps[target].kind;
                    (kind.is_twin() || matches!(kind, ProjectileKind::W098b { is_fireball: true, .. }))
                        && try_carry_missile(&mut self.players, &mut ps, carrier, target)
                }) {
                    continue;
                }
                let twins = [ps[i].kind.is_twin(), ps[j].kind.is_twin()];
                // 098c `gB`（S009 A 父弹撞**弹体**也走 `FB`→`IA`→`Jv=gB`）：`xi>0` → `SI(5,.8)`
                //   + `dB` 生成碎片（沿当前速度向）。§21.6 遗留①。
                for k in [i, j] {
                    if let ProjectileKind::W098b {
                        s009_role: S009_ROLE_A_PARENT,
                        gx,
                        kb_ji,
                        vel,
                        ..
                    } = &ps[k].kind
                    {
                        let o = ps[k].owner;
                        let xi = self.players.get(o as usize).map(|p| p.mastery[1] as f64).unwrap_or(0.0);
                        let (gx_v, kb_v) = (*gx, *kb_ji);
                        let dirv = if vel.length_squared() > Fix64::ZERO {
                            vel.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        };
                        if xi > 0.0 {
                            let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                            expiry_blasts.push((
                                o,
                                ps[k].pos,
                                radius,
                                Fix64::from_num(5.0),
                                Fix64::from_num(0.8),
                                Fix64::from_num(0.15 * xi),
                                None,
                            ));
                        }
                        fragment_spawns.push((o, ps[k].pos, dirv * Fix64::from_num(250.0), gx_v, kb_v));
                    }
                }
                for (index, is_twin) in [i, j].into_iter().zip(twins) {
                    if is_twin {
                        twin_lines.extend(finish_twins(&mut ps, index));
                    } else {
                        queue_fireball_blast(&ps[index], ps[index].pos, &mut expiry_blasts);
                        ps[index].alive = false;
                    }
                }
            }
        }
        // 2c) 应用 098b 弹跳弹的重定向（衰减后的 gx、朝下一目标的速度、记录上一跳受害者）。
        // 098b 弹跳弹的 life 是**单跳飞行时间**（spec ev），故每跳重置寿命。
        for (pi, last_victim, new_gx, new_vel) in bounce_redirs {
            if let ProjectileKind::W098b { gx, vel, target, remaining, life, .. } = &mut ps[pi].kind {
                *gx = new_gx;
                *vel = new_vel;
                *target = Some(last_victim); // 下一跳跳过本次受害者
                *remaining = *life; // 单跳寿命重置（ev 语义）
            }
        }
        // 2c2) 回旋镖命中后的「弹开 + 飞回施法者」（098c `Sb` 末尾 `call sb()`）：
        //   · 速度反向（098c：`tb = 1.5×|自身到原点|+15`，`Q/S = -tb/100 × 方向`）；
        //   · 位置推到目标半径外（`Rv[nr]+Rv[Vr]+10`）；
        //   · 进入 `Home` 阶段（`jv=Tb`：追施法者，**之后不再造成伤害**）。
        for (pi, victim) in bob_home {
            // 098c `Sb` 的弹开（关键：`Q/S` 是**每 tick（0.03s）位移**，换算成每秒要 ÷0.03）：
            //   `tb = 1.5×|自身到原点| + 15`；`Q/S = -tb/100 × dir`（dir = 自己→目标）
            //   → 每秒速度 = `tb/3`（例：距心 200 → tb=315 → 105/s 向**远离目标**侧）
            //   位置 = 目标 − (Rv[自己]+Rv[目标]+10) × dir（自己这一侧、刚好脱出碰撞半径）
            let (cur_pos, radius) = match &ps[pi].kind {
                ProjectileKind::W098b { radius, .. } => (ps[pi].pos, *radius),
                _ => continue,
            };
            // 098c `Sb`：`if xi[Vv[nr]]>0 then Iv+=…; call SI(nr,6.4+.8*Xv[nr],.5*PI)`（`PI=.95`）
            //   ⇒ 命中点 AoE（半径 `160(1+.12xi)`、伤害 = 直伤 `gx`(=6.4+.8L)、kb `.5*.95=.475`、
            //   地板 `.15xi`）；`Iv` 已置 ⇒ **排除直击者**。§21.2⑤
            if let ProjectileKind::W098b { gx, .. } = &ps[pi].kind {
                let o = ps[pi].owner;
                let xi = self.players.get(o as usize).map(|p| p.mastery[1] as f64).unwrap_or(0.0);
                if xi > 0.0 {
                    let aoe_r = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                    expiry_blasts.push((
                        o,
                        cur_pos,
                        aoe_r,
                        *gx,
                        Fix64::from_num(0.475),
                        Fix64::from_num(0.15 * xi),
                        Some(victim),
                    ));
                }
            }
            let Some(vp) = self.players.get(victim as usize) else { continue };
            let (vpos, vradius) = (vp.pos, vp.radius);
            let to_target = vpos - cur_pos;
            let dir = if to_target.length_squared() > Fix64::ZERO {
                to_target.normalized()
            } else {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            };
            let tb = Fix64::from_num(1.5) * cur_pos.length() + Fix64::from_num(15.0);
            let kick_per_sec = tb / Fix64::from_num(100.0) / Fix64::from_num(0.03);
            let new_pos = vpos - dir * (radius + vradius + Fix64::from_num(10.0));
            if let ProjectileKind::W098b { vel, bob_phase, remaining, .. } = &mut ps[pi].kind {
                *vel = -dir * kick_per_sec; // 向**远离目标**方向弹开
                *bob_phase = BoomerangPhase::Home;
                *remaining = Fix64::ZERO;
            }
            ps[pi].pos = new_pos;
        }
        // 2c2b) 应用 S005 反射盾对 098b 弹体的反射（098c `fC` 15054）：
        //   · 镜面反射 `v' = v − 2(v·n)n`（n = 弹→盾单位向量）→ 纯函数 `fix::bounce_off(v, n, 1)`
        //     （旧 `Bullet` 路径误用 `mirror_by`，数学相反：正面击中会穿盾）；
        //   · 推出重叠 `K[Vr]=K[nr]-r*dx`；
        //   · 改归属 `Vv[Vr]=Vv[nr]`（回旋镖 Ev==2 → 转回程；岩浆/链弹/双生弹保留归属）。
        for (pi, shield_owner, normal) in reflect_projs {
            let shield = &self.players[shield_owner as usize];
            let projectile = &mut ps[pi];
            if !projectile.alive {
                continue;
            }
            let ProjectileKind::W098b {
                radius, class, proj, vel, bob_phase, remaining, target, on_hit, ..
            } = &mut projectile.kind else {
                continue;
            };
            *vel = crate::fix::bounce_off(*vel, normal, Fix64::ONE);
            if *proj == crate::skill::W098bProjKind::Boomerang || *class == ProjClass::Boomerang {
                // 098c `fC` 先反射 Q/S，只清 U/w（加速度），再切到 `Tb` 回程。
                *bob_phase = BoomerangPhase::Home;
                *remaining = Fix64::ZERO;
            }
            // 推出重叠：把弹体放回盾面外（避免下一帧贴着盾反复触发）。
            projectile.pos = shield.pos - normal.normalized() * (shield.radius + *radius);
            if *class == ProjClass::ReflectTransfer {
                projectile.owner = shield_owner;
                // S003 的 target 是制导目标，换归属后重新选敌。S016A / S014A
                // 的同一字段记录上一跳或已转向，反射不能恢复已消费的状态。
                if *proj == crate::skill::W098bProjKind::Homing && *on_hit == crate::skill::W098bOnHit::Ki {
                    *target = None;
                }
            }
        }

        // 2c3) 镜像分身开火：重置开火倒计时，并从分身位置射出火球。
        for (pi, dir, dmg) in mirror_fire_queue {
            let (Some(clone_owner), Some(clone_pos)) = (ps.get(pi).map(|c| c.owner), ps.get(pi).map(|c| c.pos)) else {
                continue;
            };
            let mut fire_cd = Fix64::ZERO;
            if let ProjectileKind::Clone { fire_timer, fire_cd: cd, .. } = &mut ps[pi].kind {
                *fire_timer = *cd;
                fire_cd = *cd;
            }
            // 计时器已重置但尚未推进（避免同帧再次触发）
            if fire_cd > Fix64::ZERO {
                mirror_fires.push(Projectile {
                    owner: clone_owner,
                    kind: ProjectileKind::W098b {
                        proj: crate::skill::W098bProjKind::Straight,
                        vel: dir * Fix64::from_num(600.0),
                        speed: Fix64::from_num(600.0),
                        radius: Fix64::from_num(35.0),
                        remaining: Fix64::from_num(2.0),
                        life: Fix64::from_num(2.0),
                        gx: dmg,
                        pillar_dmg: dmg,
                        kb_ji: Fix64::ONE,
                        ignite: None,
                        blast: None,
                        target: None,
                        bob_phase: BoomerangPhase::Out,
                        on_hit: crate::skill::W098bOnHit::Ki,
                        debuff_dur: Fix64::ZERO,
                        lateral: Fix64::ZERO,
                        forward_dir: dir,
                        out_dist: Fix64::from_num(1200.0),
                        burst: 0,
                        emit_cooldown: Fix64::ZERO,
                        emit_angle: 0.0,
                        pillar_bounce: false,
                        pillar_rest: Fix64::ZERO,
                        lightning_dmg: Fix64::ZERO,
                        weaken_armed: false,
                        blast_dmg: dmg,
                        blast_floor: Fix64::ZERO,
                        blast_on_expiry: false,
                        is_fireball: true, // 分身射出的是火球（098c 会走 `ib` → 给施法者充能）
                        class: ProjClass::ReflectTransfer,
                        direct_dmg: None,
                        chase: None,
                        col_mask: W098B_COL_ALL,
                        s009_role: S009_ROLE_NONE,
                    },
                    pos: clone_pos,
                    alive: true,
                });
            }
        }

        // 3) 结算爆炸（石头 / 导弹）
        for e in &explode {
            self.explode_at(e.pos, e.owner, e.radius, e.damage, e.bomb_force, false, DeniedMode::Off, DmgFalloff::None, KbAttn::Radius);
        }

        // 4) 结算命中/持续伤害（受护盾吸收、记录击杀来源）
        for (victim, amount, from) in events {
            self.damage_player(victim, amount, from);
        }
        // 4a-bis) 持续伤害（DoT）：同上，但**不涨 Gn**（见 `dot_events` 声明处说明）。
        for (victim, amount, from) in dot_events {
            self.damage_player_dot(victim, amount, from);
        }
        for (victim, mark) in phoenix_marks {
            let player = &mut self.players[victim as usize];
            if player.alive {
                player.phoenix_marks.push(mark);
            }
        }
        // 4a) 结算弹体直接命中的击退（回旋镖 / 香蕉）
        for (victim, heal_amt) in heals.drain(..) {
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive {
                    p.hp = (p.hp + heal_amt).min(p.max_hp);
                    // 098c `PX(gX,qX)` 内部固定 `BX(id,qX)`（血）+ `DX(id,qX/2)`（张力 −奶/2，下限 0）。
                    // `heals` 队列的两处来源（S018B 力场、S014A 友军）均走 `PX`，故统一附带 `DX`。
                    p.mana = (p.mana - heal_amt.to_num::<f64>() / 2.0).max(0.0);
                }
            }
        }
        for (victim, vel, time, decay) in pushes {
            let vel = vel * self.knockback_mult;
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive {
                    if decay {
                        // 098b 衰减模型（D8）：初速缩放（有效击退减免在 push_knockback 内）。
                        p.push_knockback(vel);
                    } else {
                        p.push(vel, time); // Unity 版恒速：击退时长不再按 kb_factor 缩放（属性系统已删除）
                    }
                }
            }
        }

        // 4b) 应用撒弹线/扇形弹的产出（作为新的直射 Bullet 加入）
        for (owner, pos, dir, bspeed) in spawn.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::Bullet {
                    dir,
                    speed: bspeed,
                    damage: Fix64::from_num(SABULLET_DAMAGE),
                    radius: Fix64::from_num(0.6),
                    remaining: Fix64::from_num(SABULLET_RANGE),
                },
                pos,
                alive: true,
            });
        }
        // 4c) 应用蓄力炸弹生成的回返镖
        for (owner, pos, dir, speed) in returners.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::Returner {
                    dir,
                    speed,
                    damage: Fix64::from_num(0.0),
                    radius: Fix64::from_num(0.6),
                    push_power: Fix64::from_num(5.0),
                    push_time: Fix64::from_num(1.0),
                    owner,
                },
                pos,
                alive: true,
            });
        }
        // 4d-0) 098b AoE 爆炸（陨石命中/到期）：复用 explode_at（中心伤害+距离衰减+连线击退），
        // 伤害=gx（explode_at 内部做护甲折算），击退力=KI 公式 warlock_ki_knockback。
        // 「肉饼」减速（B4 岩浆滚石）：Speed ×0.1 buff；同时发 Pancake 表现事件（098c 播报）。
        let pancake_events: Vec<CombatEvent> = pancakes
            .iter()
            .filter_map(|(v, _, _)| self.players.get(*v as usize).map(|p| CombatEvent::Pancake { victim: *v, pos: p.pos }))
            .collect();
        for (victim, dur, owner) in pancakes.drain(..) {
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive {
                    p.add_debuff(BuffKind::Pancake, dur, ojn);
                }
            }
        }
        self.combat_events.extend(pancake_events);
        // 汲取·减速/削弱（B4-T）
        for (victim, dur) in slows.drain(..) {
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive && !p.mirror_immune() {
                    p.add_buff(BuffKind::Slow(0.5), dur);
                }
            }
        }
        // S014：移速转移 / Gn 乘子 / 回血球 / 重定向
        for (victim, val, dur, owner) in speed_steals.drain(..) {
            // 负值 = 抽敌移速（减益，×jn[攻]/jn[受]）；正值 = 自/友增益（×jn[自己]）。
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive && !p.mirror_immune() {
                    if val < 0.0 {
                        p.add_debuff(BuffKind::SpeedSteal(val), dur, ojn);
                    } else {
                        p.add_buff(BuffKind::SpeedSteal(val), dur);
                    }
                }
            }
        }
        for (victim, k, dur, owner) in gn_mults.drain(..) {
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive && !p.mirror_immune() {
                    if k < 1.0 {
                        p.add_debuff(BuffKind::GnMult(k), dur, ojn);
                    } else {
                        p.add_buff(BuffKind::GnMult(k), dur);
                    }
                }
            }
        }
        for (owner, pos, heal) in drain_orbs.drain(..) {
            // 回血球（098c 命中后 `OO(2,…)` + `jv=Pi=ZB`）：从命中点飞向施法者，抵达 64 内治疗。
            spawn_orbs.push((owner, pos, heal));
        }
        // 重定向（S014）：A 到点 / B 命中友军 → 朝指定对象以 600/s **瞬时**转向（098c 直接 `Q=T*600*.03`）。
        for (pi, skip, speed, life, enemy_only) in re_aims.drain(..) {
            let (ppos, powner) = match ps.get(pi) {
                Some(p) if p.alive => (p.pos, p.owner),
                _ => continue,
            };
            let my_team = self.players.get(powner as usize).map(|p| p.team);
            let mut best: Option<(Fix64, u32)> = None;
            for q in self.players.iter() {
                if !q.alive || q.id == powner || q.id == skip {
                    continue;
                }
                if enemy_only && my_team == Some(q.team) {
                    continue;
                }
                let ds = (q.pos - ppos).length_squared();
                if best.map(|(b, _)| ds < b).unwrap_or(true) {
                    best = Some((ds, q.id));
                }
            }
            if let Some((_, tid)) = best {
                let d = self.players[tid as usize].pos - ppos;
                if d.length_squared() > Fix64::ZERO {
                    if let ProjectileKind::W098b { vel, remaining, target, .. } = &mut ps[pi].kind {
                        *vel = d.normalized() * Fix64::from_num(speed);
                        *remaining = Fix64::from_num(life);
                        *target = Some(tid); // 兼作“已重定向”标记
                    }
                }
            }
        }
        // S003 自撞 Burn out（098c `lb` Hr 分支）：`Hr=false, ev=0, Q*=0.2, U=w=0`——结束硬体冲刺并大幅减速。
        for pid in homing_burnouts.drain(..) {
            if let Some(p) = self.players.get_mut(pid as usize) {
                p.end_burning_dash();
                p.cur_vel = p.cur_vel * Fix64::from_num(0.2);
                p.kb_vel = p.kb_vel * Fix64::from_num(0.2);
                if let Some(c) = p.control.as_mut() {
                    c.vel = c.vel * Fix64::from_num(0.2);
                }
            }
        }
        // S014B：命中友军后清 `bv/Nv`（`oc`：`set bv[nr]=false` / `set Nv[nr]=false`）。
        for pi in weaken_disarm.drain(..) {
            if let Some(pr) = ps.get_mut(pi) {
                if let ProjectileKind::W098b { weaken_armed, .. } = &mut pr.kind {
                    *weaken_armed = false;
                }
            }
        }
        // 禁锢·沉默（B4-Y）：禁施法（可移动）；098c `AC` 另 `aR(被沉默者)` —— 断其自己的链。
        for (victim, dur, owner) in silences.drain(..) {
            let ojn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
            if let Some(p) = self.players.get_mut(victim as usize) {
                if p.alive && !p.mirror_immune() {
                    p.add_debuff(BuffKind::Silenced, dur, ojn);
                }
            }
            // 098c `AC`：`aR(被沉默者)` —— 断其自己的链。
            // 注意：本段在 `step_projectiles` 内，弹体已 `mem::take` 到 `ps`，须对 `ps` 操作。
            ps.retain(|p| !matches!(&p.kind, ProjectileKind::Tether { owner: o, .. } if *o == victim));
        }
        // 098c 播报：同一施法者本 tick 沉默 ≥ 3 个目标（Silencer）。
        {
            let mut counts: Vec<(u32, u32)> = Vec::new();
            for (owner, _) in silence_src.drain(..) {
                match counts.iter_mut().find(|(o, _)| *o == owner) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((owner, 1)),
                }
            }
            for (owner, n) in counts {
                if n >= 3 {
                    let pos = self
                        .players
                        .get(owner as usize)
                        .map(|p| p.pos)
                        .unwrap_or(Vec2::new(Fix64::ZERO, Fix64::ZERO));
                    self.combat_events.push(CombatEvent::Silencer { owner, pos });
                }
            }
        }
        // 098c VB: a missile contact adds area; opposing boulders detonate.
        for mi in 0..ps.len() {
            let boulder = ps[mi];
            let ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Magma,
                mut radius,
                col_mask,
                ..
            } = boulder.kind else {
                continue;
            };
            if !boulder.alive || col_mask & W098B_COL_MISSILE == 0 {
                continue;
            }
            let Some(owner) = self.players.get(boulder.owner as usize) else {
                continue;
            };
            let owner_team = owner.team;
            let owner_mastery = owner.mastery[1];
            for oi in 0..ps.len() {
                let other = ps[oi];
                if !other.alive || other.owner == boulder.owner
                    || self.players.get(other.owner as usize).map(|p| p.team) == Some(owner_team)
                {
                    continue;
                }
                let other_boulder = matches!(other.kind, ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Magma, col_mask, ..
                } if col_mask & W098B_COL_MISSILE != 0);
                // The eligible counterpart is another boulder or a projectile that can hit class 1.
                if !other_boulder && other.kind.missile_collision().is_none_or(|(_, mask)| mask & 1 == 0) {
                    continue;
                }
                let other_radius = match other.kind {
                    ProjectileKind::W098b { radius, .. } => radius,
                    _ => other.kind.missile_radius(),
                };
                let reach = radius + other_radius;
                if (other.pos - boulder.pos).length_squared() > reach * reach {
                    continue;
                }
                if try_carry_missile(&mut self.players, &mut ps, oi, mi) {
                    // The boulder is no longer at the position used for this scan.
                    break;
                }
                if other_boulder {
                    for index in [mi, oi] {
                        let projectile = &mut ps[index];
                        projectile.alive = false;
                        if let ProjectileKind::W098b { blast: Some(br), blast_dmg, kb_ji, blast_floor, .. } =
                            projectile.kind
                        {
                            expiry_blasts.push((
                                projectile.owner, projectile.pos, br, blast_dmg, kb_ji, blast_floor, None,
                            ));
                        }
                    }
                    break;
                }

                if other.kind.is_twin() {
                    twin_lines.extend(finish_twins(&mut ps, oi));
                } else {
                    queue_fireball_blast(&other, other.pos, &mut expiry_blasts);
                    ps[oi].alive = false;
                }
                radius = (radius * radius + Fix64::from_num(1000)).sqrt();
                if let ProjectileKind::W098b { radius: live_radius, blast, .. } = &mut ps[mi].kind {
                    *live_radius = radius;
                    if blast.is_some() {
                        *blast = Some(magma_blast_radius(radius, owner_mastery));
                    }
                }
            }
        }
        // 碎裂/侧弹生成（B4 S009 双形态）
        // S009 小子弹（098c `CB`/`cB`）：`Av[+1/+3]`（术士+障碍）、`xv=-1` → 撞柱**被销毁、不伤柱**、不与其他弹体互撞。
        for (owner, pos, vel, gx, speed, radius, life, kb_ji) in spawn_bullets.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Straight,
                    vel,
                    speed,
                    radius,
                    remaining: life,
                    life,
                    gx,
                    pillar_dmg: Fix64::ZERO, // `BB` 只对 `nv==1` 伤害 → 不伤柱
                    kb_ji,
                    ignite: None,
                    blast: None,
                    target: None,
                    bob_phase: BoomerangPhase::Out,
                    on_hit: crate::skill::W098bOnHit::Ki,
                    debuff_dur: Fix64::ZERO,
                    lateral: Fix64::ZERO,
                    forward_dir: vel.normalized(),
                    out_dist: life * speed,
                    burst: 0,
                    emit_cooldown: Fix64::ZERO,
                    emit_angle: 0.0,
                    pillar_bounce: false, // `xv` 未设（默认 -1）→ 撞柱销毁（非反弹）
                    pillar_rest: Fix64::ZERO,
                    lightning_dmg: Fix64::ZERO,
                    weaken_armed: false,
                    blast_dmg: gx,
                    blast_floor: Fix64::ZERO,
                    blast_on_expiry: false,
                    is_fireball: false,
                    class: ProjClass::ReflectTransfer, // S009 子弹无 `Ev`(0) ⇒ 可反射（`Ev==9` 从未设置）
                    direct_dmg: None, // 碎片用分级 `gx`（098c `CB`：`2.5+.5*Xv`）
                    chase: None,
                    col_mask: W098B_COL_UNIT | W098B_COL_OBSTACLE,
                    s009_role: S009_ROLE_NONE,
                },
                pos,
                alive: true,
            });
        }
        // S009 A 碎片（098c `dB`）：速度 250 沿父弹方向、寿命 0.48、半径 50、`xv=1`（撞柱反弹）、
        // 只与障碍碰撞（`Av[+3]`）、无单位/弹体碰撞；每 0.12s 喷 2 枚小子弹。
        for (owner, pos, vel, gx, kb_ji) in fragment_spawns.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Straight,
                    vel,
                    speed: Fix64::from_num(250.0),
                    radius: Fix64::from_num(50.0),
                    remaining: Fix64::from_num(0.48),
                    life: Fix64::from_num(0.48),
                    gx,
                    pillar_dmg: Fix64::ZERO,
                    kb_ji,
                    ignite: None,
                    blast: None,
                    target: None,
                    bob_phase: BoomerangPhase::Out,
                    on_hit: crate::skill::W098bOnHit::Ki, // 无单位碰撞（col_mask 无 UNIT），不会命中
                    debuff_dur: Fix64::ZERO,
                    lateral: Fix64::ZERO,
                    forward_dir: vel.normalized(),
                    out_dist: Fix64::from_num(0.48 * 250.0),
                    burst: 0,
                    emit_cooldown: Fix64::from_num(0.001), // 首帧即喷（JASS `CB` 在 ev=0.48 就喷）
                    emit_angle: 0.0,
                    pillar_bounce: true,
                    pillar_rest: Fix64::ONE,
                    lightning_dmg: Fix64::ZERO,
                    weaken_armed: false,
                    blast_dmg: gx,
                    blast_floor: Fix64::ZERO,
                    blast_on_expiry: false,
                    is_fireball: false,
                    class: ProjClass::ReflectTransfer, // S009 碎片无 `Ev`(0)；本体只撞障碍，不受盾影响
                    direct_dmg: None,
                    chase: None,
                    col_mask: W098B_COL_OBSTACLE,
                    s009_role: S009_ROLE_A_FRAGMENT,
                },
                pos,
                alive: true,
            });
        }
        // S018B 力场弹到点：生成力场（098c `Lc`：`heal_team=true`，半径已含范围精通缩放）。
        for (owner, pos, radius, dps, heal, dur) in star_spawns.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::Star {
                    owner,
                    radius,
                    damage_per_sec: dps,
                    heal_per_sec: heal,
                    remaining: dur,
                    heal_team: true,
                },
                pos,
                alive: true,
            });
        }
        for (owner, center, br, dmg, ji, floor, excl) in expiry_blasts.drain(..) {
            self.explode_at_ex(center, owner, br, dmg, Fix64::from_num(100.0) * dmg * ji, false, DeniedMode::Off, DmgFalloff::FloorMul(floor), KbAttn::Fixed, excl);
        }
        // 陨石落地（098c `oB`）：中心伤害 `12+2L`，随距离衰减 `(1 - d/(400+40xi))`，同队/自身免疫。
        for (owner, center, radius, damage, kb_ji, denom) in delayed_blasts.drain(..) {
            // 陨石 `oB`：伤害 `Zb`（含距离），但击退 `mI(...,.75)` 是**固定系数** → `KbAttn::Fixed`。
            self.explode_at(center, owner, radius, damage, Fix64::from_num(100.0) * damage * kb_ji, true, DeniedMode::Off, DmgFalloff::Mul(denom), KbAttn::Fixed);
            // 098c `oB` 遍历的是**小写 `kv`（全对象表）**且条件 `nv==1 or Dv or fv` ⇒ **可摧毁柱与飞行物一样吃伤**
            // （`mI`→`hI` 对 `Dv` 转 `FI`）。同一 `Zb` 距离衰减；柱归零则破。
            let mut oi = 0;
            while oi < self.obstacles.len() {
                let dist = (self.obstacles[oi].pos - center).length();
                if dist <= radius {
                    let frac = (Fix64::ONE - dist / denom).max(Fix64::ZERO);
                    let dmg = (damage * frac).to_num::<f64>().ceil() as u32;
                    if dmg > 0 {
                        let o = &mut self.obstacles[oi];
                        o.hp = o.hp.saturating_sub(dmg);
                        if o.hp == 0 {
                            let ppos = o.pos;
                            self.combat_events.push(CombatEvent::PillarBreak { pos: ppos });
                            self.obstacles.remove(oi);
                            continue;
                        }
                    }
                }
                oi += 1;
            }
        }
        // 4d) 098b 命中点燃场（S000 火球 xc）：命中处半径 75（spec aoe_radius_obj）、
        // 时长 2.5s（consolidated：2.5×jn），总量均摊为 DPS。复用 Star 的静态区域伤害。
        for (owner, pos, total, secs) in ignites.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::Star {
                    owner,
                    radius: Fix64::from_num(75.0),
                    damage_per_sec: total / secs,
                    heal_per_sec: Fix64::ZERO,
                    remaining: secs,
                            heal_team: false,
                        },
                pos,
                alive: true,
            });
        }

        // 4e) 链体（锁链）落地：作为持久 Tether 加入，逐帧对绑定目标施加每秒伤害 + 符号拉拽。
        for t in tether_spawns.drain(..) {
            ps.push(t);
        }
        // 4e-b) 链弹撞柱落地（1b 旁路队列）。
        for t in pillar_tether_spawns.drain(..) {
            ps.push(t);
        }
        // 4f) 镜像分身火球：作为普通 W098b 火弹加入。
        for f in mirror_fires.drain(..) {
            ps.push(f);
        }
        // 4g) S014 回血球（098c `ZB`）：从命中点起飞、以 667/s 追施法者，抵达 64 内治疗 `gx` 并销毁。
        for (owner, pos, heal) in spawn_orbs.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Homing,
                    vel: Vec2::new(Fix64::ZERO, Fix64::ZERO),
                    speed: Fix64::from_num(ORB_SPEED),
                    radius: Fix64::from_num(27.0), // 098c `Rv`（A 弹体 27 / B 35）——回血球不参与碰撞，仅占位
                    remaining: Fix64::from_num(5.0),
                    life: Fix64::from_num(5.0),
                    gx: heal, // ← 这里 gx 表达“治疗量”
                    pillar_dmg: Fix64::ZERO, // 回血球不与柱子碰撞，占位
                    col_mask: 0,              // 回血球不参与任何碰撞
                    s009_role: S009_ROLE_NONE,
                    kb_ji: Fix64::ZERO,
                    ignite: None,
                    blast: None,
                    target: Some(owner), // 追施法者
                    bob_phase: BoomerangPhase::Out,
                    on_hit: crate::skill::W098bOnHit::DrainOrb,
                    debuff_dur: Fix64::ZERO,
                    lateral: Fix64::ZERO,
                    forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                    out_dist: Fix64::ZERO,
                    burst: 0,
                    emit_cooldown: Fix64::ZERO,
                    emit_angle: 0.0,
                    pillar_bounce: false,
                    pillar_rest: Fix64::ONE,
                    lightning_dmg: Fix64::ZERO,
                    weaken_armed: false,
                    blast_dmg: Fix64::ZERO,
                    blast_floor: Fix64::ZERO,
                    blast_on_expiry: false,
                    is_fireball: false,
                    class: ProjClass::Inert, // S014 回血球不与玩家碰撞
                    direct_dmg: None,
                    chase: None,
                },
                pos,
                alive: true,
            });
        }
        // 4h) S016B 魂（098c `cc` 13633）：从命中点起飞、以 400/s（`$C`=12/tick）飞回施法者，
        // 抵达 64 内才清 `S016` 冷却（`Nc`）。魂不参与碰撞（`SoulReturn`）。
        for (owner, pos) in recharge_souls.drain(..) {
            ps.push(Projectile {
                owner,
                kind: ProjectileKind::W098b {
                    proj: crate::skill::W098bProjKind::Homing,
                    vel: Vec2::new(Fix64::ZERO, Fix64::ZERO),
                    speed: Fix64::from_num(400.0), // 098c `cc`：`$C`=12/tick ÷ .03 = 400/s
                    radius: Fix64::from_num(27.0),
                    remaining: Fix64::from_num(5.0),
                    life: Fix64::from_num(5.0),
                    gx: Fix64::ZERO,
                    pillar_dmg: Fix64::ZERO,
                    kb_ji: Fix64::ZERO,
                    ignite: None,
                    blast: None,
                    target: Some(owner), // 追施法者
                    bob_phase: BoomerangPhase::Out,
                    col_mask: 0, // 魂不参与碰撞
                    s009_role: S009_ROLE_NONE,
                    on_hit: crate::skill::W098bOnHit::SoulReturn,
                    debuff_dur: Fix64::ZERO,
                    lateral: Fix64::ZERO,
                    forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                    out_dist: Fix64::ZERO,
                    burst: 0,
                    emit_cooldown: Fix64::ZERO,
                    emit_angle: 0.0,
                    pillar_bounce: false,
                    pillar_rest: Fix64::ONE,
                    lightning_dmg: Fix64::ZERO,
                    weaken_armed: false,
                    blast_dmg: Fix64::ZERO,
                    blast_floor: Fix64::ZERO,
                    blast_on_expiry: false,
                    is_fireball: false,
                    class: ProjClass::Inert, // 魂不参与碰撞
                    direct_dmg: None,
                    chase: None,
                },
                pos,
                alive: true,
            });
        }
        // 4i) S017B (098c cC → BC): resolve the line between the two paired endpoints.
        for (owner, p1, p2) in twin_lines {
            let owner_team = self.players.get(owner as usize).map(|p| p.team);
            let seg = p2 - p1;
            let len = seg.length();
            if len <= Fix64::ZERO {
                continue;
            }
            self.lightning_visual.push((p1, p2, Fix64::from_num(0.4)));
            let dirv = seg / len;
            let perp = Vec2::new(-dirv.y, dirv.x);
            let mut hits: Vec<u32> = Vec::new();
            for q in self.players.iter() {
                if !q.alive || Some(q.team) == owner_team || q.mirror_immune() {
                    continue;
                }
                let rel = q.pos - p1;
                let along = rel.dot(dirv);
                let perp_dist = rel.dot(perp).abs();
                if perp_dist < Fix64::from_num(100.0) && along > Fix64::ZERO && along < len {
                    hits.push(q.id);
                }
            }
            if !hits.is_empty() {
                // 098c `AC(受害, 攻方)`：**逐 7 技能槽**沉默。
                // 基准 = 攻方 S017 等级；对照 = 受害该树已购技能等级；`diff>= -2` 且受害有该槽 →
                // 沉默 `(5+diff)*jn[攻]/jn[受]` 秒（**R 槽（098c slot3）再 ×0.5**）。
                // F 树不在 098c 7 槽内 → 不沉默；`nc`/`JO`/`Jn` 只是表现/统计 → 不建模。
                let att_s017 = self
                    .players
                    .get(owner as usize)
                    .map(|o| o.skill_levels[crate::skill::SkillId::S017.as_u32() as usize] as f64)
                    .unwrap_or(0.0);
                let att_jn = self.players.get(owner as usize).map(|o| o.jn()).unwrap_or(1.0);
                for v in &hits {
                    if let Some(p) = self.players.get_mut(*v as usize) {
                        let ratio = att_jn / p.jn();
                        for tree in [
                            crate::skill::SkillTree::G,
                            crate::skill::SkillTree::D,
                            crate::skill::SkillTree::E,
                            crate::skill::SkillTree::R,
                            crate::skill::SkillTree::T,
                            crate::skill::SkillTree::Y,
                            crate::skill::SkillTree::C,
                        ] {
                            if !tree.silenced_by_ac() {
                                continue;
                            }
                            // 受害在该树已购的技能及其等级（每树只选一个）。
                            let owned = tree
                                .skills_in_tree()
                                .iter()
                                .map(|s| (*s, p.skill_levels[s.as_u32() as usize]))
                                .find(|(_, l)| *l > 0);
                            let Some((_sk, lvl)) = owned else { continue };
                            let diff = att_s017 - lvl as f64;
                            if diff < -2.0 {
                                continue; // 等级差过小：该槽免疫
                            }
                            let mut d = (5.0 + diff) * ratio;
                            if tree == crate::skill::SkillTree::R {
                                d *= 0.5; // 098c slot3（`Wr`）特殊 0.5×
                            }
                            let idx = tree.index();
                            let dfix = Fix64::from_num(d.max(0.0));
                            if dfix > p.silenced_trees[idx] {
                                p.silenced_trees[idx] = dfix;
                            }
                        }
                    }
                }
                // 098c `AC`：`aR(被沉默者)` —— 断其自己的链（弹体已 `mem::take` 到 `ps`）。
                ps.retain(|p| !matches!(&p.kind, ProjectileKind::Tether { owner: o, .. } if hits.contains(o)));
            }
            if hits.len() > 2 {
                self.combat_events.push(CombatEvent::Silencer { owner, pos: (p1 + p2) / Fix64::from_num(2.0) });
            }
        }
        // 5) 写回并清除已死亡/失效的弹体
        ps.retain(|p| p.alive);
        self.projectiles = ps;
        for id in armed_rewinds {
            if self.players.get(id as usize).is_some_and(|p| p.alive && p.rewind.is_none()) {
                self.clear_rewind_links(id);
            }
        }
    }

    /// Sweep a carrier against pillars and shield surfaces within its remaining lifetime.
    fn advance_carry_missile(
        &mut self,
        projectile: &mut Projectile,
        dt: Fix64,
        player_motion: &[Option<(Vec2, Vec2)>],
    ) {
        let ProjectileKind::W098b { mut vel, remaining, radius, target, .. } = projectile.kind else {
            return;
        };
        // pB stores the original caster in Fv. fC changes Vv without changing Fv.
        // A carrier from an older snapshot still has its original owner.
        let caster = target.unwrap_or(projectile.owner);
        let mut travel = remaining.min(dt).max(Fix64::ZERO);
        let mut sweep = StraightSweep {
            start: projectile.pos,
            start_time: Fix64::ZERO,
            tick_fraction: if dt > Fix64::ZERO { travel / dt } else { Fix64::ZERO },
            reflected: false,
            contact: None,
        };
        while travel > Fix64::ZERO {
            projectile.pos = sweep.start + vel * travel;
            let Some((time, contact, pos)) =
                self.first_straight_contact(projectile, sweep, player_motion, &[])
            else {
                break;
            };
            match contact {
                StraightContact::Pillar(index) => {
                    if let Some(player) = self.players.get_mut(caster as usize).filter(|p| p.alive) {
                        std::mem::swap(&mut player.pos, &mut self.obstacles[index].pos);
                        player.move_target = None;
                    }
                    projectile.alive = false;
                    return;
                }
                StraightContact::Shield(defender, normal) => {
                    let center = pos + normal;
                    let normal = if normal == Vec2::ZERO { vel } else { normal };
                    vel = crate::fix::bounce_off(vel, normal, Fix64::ONE);
                    projectile.pos = center - normal.normalized() * (self.players[defender as usize].radius + radius);
                    projectile.owner = defender;
                    if sweep.reflected {
                        break;
                    }
                    sweep.reflected = true;
                    sweep.start = projectile.pos;
                    sweep.start_time = time;
                    travel = dt * (sweep.tick_fraction - time);
                }
                StraightContact::Player(..) => break, // CarrySelf has no player contact mask.
            }
        }
        if remaining <= dt {
            if let Some(player) = self.players.get_mut(caster as usize).filter(|p| p.alive) {
                player.pos = projectile.pos;
                player.move_target = None;
            }
            projectile.alive = false;
        } else if let ProjectileKind::W098b { vel: speed, remaining: life, target, .. } = &mut projectile.kind {
            *speed = vel;
            *life -= dt;
            *target = Some(caster);
        }
    }

    /// Resolve the first contact along each straight fireball path in frame-time order.
    fn resolve_fireball_contacts(
        &mut self,
        projectiles: &mut [Projectile],
        sweeps: &mut [Option<StraightSweep>],
        player_motion: &[Option<(Vec2, Vec2)>],
        dt: Fix64,
        expiry_blasts: &mut Vec<ExpiryBlast>,
    ) {
        use std::{cmp::Reverse, collections::BinaryHeap};

        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Event {
            World(usize),
            Pair(usize, usize, bool, bool),
        }

        let flights: Vec<_> = sweeps.iter().enumerate().filter_map(|(index, sweep)| {
            let sweep = (*sweep)?;
            let projectile = &projectiles[index];
            if !projectile.alive {
                return None;
            }
            Some((index, projectile, sweep))
        }).collect();
        if flights.is_empty() {
            return;
        }
        let mut destroyed = vec![false; self.obstacles.len()];
        let mut world_contacts = vec![None; projectiles.len()];
        let mut pending = BinaryHeap::new();
        for &(index, projectile, sweep) in &flights {
            if let Some((time, contact, pos)) =
                self.first_straight_contact(projectile, sweep, player_motion, &destroyed)
            {
                world_contacts[index] = Some((contact, pos));
                pending.push(Reverse((time, Event::World(index))));
            }
        }

        for (slot, &(i, a, sa)) in flights.iter().enumerate() {
            for &(j, b, sb) in &flights[slot + 1..] {
                if let Some(time) = self.fireball_pair_contact(a, sa, b, sb) {
                    pending.push(Reverse((time, Event::Pair(i, j, sa.reflected, sb.reflected))));
                }
            }
        }
        // World events precede pairs at equal time. Pillar slots stay stable during the queue.
        while let Some(Reverse((time, event))) = pending.pop() {
            match event {
                Event::World(index) => {
                    let projectile = &mut projectiles[index];
                    if !projectile.alive {
                        continue;
                    }
                    let (Some(sweep), Some((contact, pos))) =
                        (&mut sweeps[index], world_contacts[index].take())
                    else {
                        continue;
                    };
                    if let StraightContact::Pillar(pillar) = contact {
                        if destroyed[pillar] {
                            if let Some((time, next, pos)) =
                                self.first_straight_contact(projectile, *sweep, player_motion, &destroyed)
                            {
                                world_contacts[index] = Some((next, pos));
                                pending.push(Reverse((time, Event::World(index))));
                            }
                            continue;
                        }
                        let ProjectileKind::W098b {
                            radius, vel, pillar_dmg, pillar_bounce, pillar_rest, blast, blast_dmg, kb_ji,
                            blast_floor, ..
                        } = &mut projectile.kind else {
                            continue;
                        };
                        projectile.pos = pos;
                        if *pillar_bounce {
                            let obstacle = self.obstacles[pillar];
                            let delta = pos - obstacle.pos;
                            let normal = if delta == Vec2::ZERO {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            } else {
                                delta.normalized()
                            };
                            *vel = crate::fix::bounce_off(*vel, normal, *pillar_rest);
                            projectile.pos = obstacle.pos + normal * (obstacle.radius + *radius);
                        } else {
                            projectile.alive = false;
                            if let Some(br) = *blast {
                                expiry_blasts.push((
                                    projectile.owner, pos, br, *blast_dmg, *kb_ji, *blast_floor, None,
                                ));
                            }
                        }
                        destroyed[pillar] = self.damage_pillar(pillar, pillar_dmg.to_num::<f64>());
                    } else if let StraightContact::Shield(defender, normal) = contact {
                        let ProjectileKind::W098b { vel, radius, blast, blast_floor, .. } = &mut projectile.kind else {
                            continue;
                        };
                        let center = pos + normal;
                        let normal = if normal == Vec2::ZERO { *vel } else { normal };
                        *vel = crate::fix::bounce_off(*vel, normal, Fix64::ONE);
                        projectile.owner = defender;
                        // 098c Xb/Ob -> SI reads the current owner's range mastery.
                        (*blast, *blast_floor) = fireball_blast(self.players[defender as usize].mastery[1]);
                        projectile.pos = center - normal.normalized() * (self.players[defender as usize].radius + *radius);
                        // Resume one reflected segment per tick. A second shield still reflects,
                        // but waits for the next tick to move, including overlapping shields.
                        if !sweep.reflected && time < sweep.tick_fraction {
                            sweep.reflected = true;
                            sweep.start_time = time;
                            sweep.start = projectile.pos;
                            projectile.pos += *vel * (dt * (sweep.tick_fraction - time));
                            if let Some((time, next, pos)) =
                                self.first_straight_contact(projectile, *sweep, player_motion, &destroyed)
                            {
                                world_contacts[index] = Some((next, pos));
                                pending.push(Reverse((time, Event::World(index))));
                            }
                            let reflected = *sweep;
                            for (other_index, other) in projectiles.iter().enumerate() {
                                if other_index == index {
                                    continue;
                                }
                                let Some(other_sweep) = sweeps[other_index] else {
                                    continue;
                                };
                                if let Some(time) = self.fireball_pair_contact(
                                    &projectiles[index], reflected, other, other_sweep,
                                ) {
                                    let event = if index < other_index {
                                        Event::Pair(index, other_index, reflected.reflected, other_sweep.reflected)
                                    } else {
                                        Event::Pair(other_index, index, other_sweep.reflected, reflected.reflected)
                                    };
                                    pending.push(Reverse((time, event)));
                                }
                            }
                            continue;
                        }
                    } else {
                        projectile.pos = pos;
                    }
                    sweep.contact = Some(contact);
                }
                Event::Pair(i, j, reflected_i, reflected_j) => {
                    let (Some(a), Some(b)) = (sweeps[i], sweeps[j]) else {
                        continue;
                    };
                    if !projectiles[i].alive || !projectiles[j].alive
                        || a.contact.is_some() || b.contact.is_some()
                        || a.reflected != reflected_i || b.reflected != reflected_j
                    {
                        continue;
                    }
                    for (index, sweep) in [(i, a), (j, b)] {
                        #[cfg(feature = "combat-trace")]
                        if index == i {
                            self.combat_events.push(CombatEvent::Trace { kind: "missile_collision", source: Some(projectiles[i].owner), subject: projectiles[j].owner, hp_after: None });
                        }
                        let projectile = &mut projectiles[index];
                        let center = sweep.position_at(projectile.pos, time);
                        queue_fireball_blast(projectile, center, expiry_blasts);
                        projectile.alive = false;
                    }
                }
            }
        }
        let mut destroyed = destroyed.into_iter();
        self.obstacles.retain(|_| !destroyed.next().unwrap_or(false));
    }

    fn fireball_pair_contact(
        &self,
        a: &Projectile,
        sa: StraightSweep,
        b: &Projectile,
        sb: StraightSweep,
    ) -> Option<Fix64> {
        if !a.alive || !b.alive || sa.contact.is_some() || sb.contact.is_some()
            || a.owner == b.owner || a.kind.missile_collision().is_none()
            || b.kind.missile_collision().is_none()
        {
            return None;
        }
        let team_a = self.players.get(a.owner as usize).map(|p| p.team);
        let team_b = self.players.get(b.owner as usize).map(|p| p.team);
        let start = sa.start_time.max(sb.start_time);
        let end = sa.tick_fraction.min(sb.tick_fraction);
        if (team_a.is_some() && team_a == team_b) || start > end {
            return None;
        }
        let offset = sb.position_at(b.pos, start) - sa.position_at(a.pos, start);
        let radius = a.kind.missile_radius() + b.kind.missile_radius();
        if offset.length_squared() <= radius * radius {
            return Some(start);
        }
        let end_offset = sb.position_at(b.pos, end) - sa.position_at(a.pos, end);
        let relative = offset - end_offset;
        let length = relative.length();
        if length == Fix64::ZERO {
            return None;
        }
        if let Some(distance) = circle_entry(offset, relative / length, length, radius, false) {
            Some(start + (end - start) * (distance / length))
        } else {
            (end_offset.length_squared() <= radius * radius).then_some(end)
        }
    }

    /// Record the break once. The caller decides when its obstacle indices can be shifted.
    fn damage_pillar(&mut self, index: usize, damage: f64) -> bool {
        let pillar = &mut self.obstacles[index];
        if damage > 0.0 {
            pillar.hp = pillar.hp.saturating_sub(damage.ceil() as u32);
        }
        if pillar.hp == 0 {
            self.combat_events.push(CombatEvent::PillarBreak { pos: pillar.pos });
            true
        } else {
            false
        }
    }

    /// Select one contact against a pillar, shield, or player before running the usual hit logic.
    fn first_straight_contact(
        &self,
        projectile: &Projectile,
        sweep: StraightSweep,
        player_motion: &[Option<(Vec2, Vec2)>],
        destroyed: &[bool],
    ) -> Option<(Fix64, StraightContact, Vec2)> {
        let ProjectileKind::W098b { radius, col_mask, on_hit, .. } = projectile.kind else {
            return None;
        };
        let start = sweep.start;
        let motion = projectile.pos - start;
        let mut first = None;
        let mut consider = |contact, center, center_motion, other_radius, shield| {
            let offset: Vec2 = center - start;
            let relative = motion - center_motion;
            let length = relative.length();
            let dir = if length > Fix64::ZERO { relative / length } else { Vec2::ZERO };
            if let Some(distance) = circle_entry(offset, dir, length, radius + other_radius, shield) {
                let fraction = if length > Fix64::ZERO { distance / length } else { Fix64::ZERO };
                if first.is_none_or(|(best, _)| fraction < best) {
                    let normal = offset - relative * fraction;
                    let contact = match contact {
                        StraightContact::Player(id, _) => StraightContact::Player(id, normal),
                        StraightContact::Shield(id, _) => StraightContact::Shield(id, normal),
                        pillar => pillar,
                    };
                    first = Some((fraction, contact));
                }
            }
        };
        // At equal distance, retain pillar precedence and the iteration order within each class.
        if col_mask & W098B_COL_OBSTACLE != 0 {
            for (i, pillar) in self.obstacles.iter().enumerate() {
                if !destroyed.get(i).copied().unwrap_or(false) {
                    consider(StraightContact::Pillar(i), pillar.pos, Vec2::ZERO, pillar.radius, false);
                }
            }
        }
        let hits_players = col_mask & W098B_COL_UNIT != 0;
        let carry = on_hit == crate::skill::W098bOnHit::CarrySelf;
        let hits_shields = col_mask & W098B_COL_OBSTACLE != 0;
        if hits_players || (carry && hits_shields) {
            let owner_team = self.players.get(projectile.owner as usize).map(|p| p.team);
            for (slot, player) in self.players.iter().enumerate() {
                if !player.alive || player.id == projectile.owner || Some(player.team) == owner_team {
                    continue;
                }
                let shield = hits_shields && player.shield();
                if !hits_players && !shield {
                    continue;
                }
                // Rewinds and later position corrections must not create a sweep across the jump.
                let (before, after) = player_motion.get(slot).copied().flatten()
                    .filter(|(_, end)| *end == player.pos)
                    .unwrap_or((player.pos, player.pos));
                let contact = if shield {
                    StraightContact::Shield(player.id, Vec2::ZERO)
                } else {
                    StraightContact::Player(player.id, Vec2::ZERO)
                };
                let travel = after - before;
                consider(contact, before + travel * sweep.start_time,
                    travel * (sweep.tick_fraction - sweep.start_time), player.radius, shield);
            }
        }
        first.map(|(fraction, contact)| {
            let time = sweep.start_time + fraction * (sweep.tick_fraction - sweep.start_time);
            (time, contact, start + motion * fraction)
        })
    }

    /// 射线-圆求交：返回 (沿射线距离 t, 交点)。无交返回 None。圆需在射线前方。
    fn ray_circle_t(origin: Vec2, dir: Vec2, center: Vec2, radius: Fix64) -> Option<(Fix64, Vec2)> {
        let oc = center - origin;
        let proj = oc.dot(dir);
        if proj < Fix64::ZERO {
            return None; // 圆心在射线后方
        }
        let perp_sq = oc.length_squared() - proj * proj;
        let r_sq = radius * radius;
        if perp_sq > r_sq {
            return None;
        }
        let back = (r_sq - perp_sq).sqrt();
        let t = proj - back; // 进入点
        if t < Fix64::ZERO {
            // 原点已在圆内：t=0
            Some((Fix64::ZERO, origin))
        } else {
            Some((t, origin + dir * t))
        }
    }

    /// 找到离某个位置最近、且不是 `owner` 的存活玩家。
    fn nearest_enemy(&self, pos: Vec2, owner: u32) -> Option<Vec2> {
        let owner_team = self.players.get(owner as usize).map(|p| p.team);
        let mut best: Option<(Fix64, Vec2)> = None;
        for p in self.players.iter() {
            if !p.alive || p.id == owner || Some(p.team) == owner_team {
                continue;
            }
            let d = (p.pos - pos).length_squared();
            if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                best = Some((d, p.pos));
            }
        }
        best.map(|(_, v)| v)
    }

    /// 距 `anchor` 最近的非 `owner` 存活玩家（用于 D3 导弹锁定点击处最近目标）。
    fn nearest_other_enemy(&self, anchor: Vec2, owner: u32) -> Option<Vec2> {
        let owner_team = self.players.get(owner as usize).map(|p| p.team);
        let mut best: Option<(Fix64, Vec2)> = None;
        for p in self.players.iter() {
            if !p.alive || p.id == owner || Some(p.team) == owner_team {
                continue;
            }
            let d = (p.pos - anchor).length_squared();
            if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                best = Some((d, p.pos));
            }
        }
        best.map(|(_, v)| v)
    }

    /// 距 `pos` 最近的非 `owner`、且 id != `skip` 的存活玩家（供链镖跳跃用）。
    fn nearest_enemy_excl(&self, pos: Vec2, owner: u32, skip: u32) -> Option<Vec2> {
        let owner_team = self.players.get(owner as usize).map(|p| p.team);
        let mut best: Option<(Fix64, Vec2)> = None;
        for p in self.players.iter() {
            if !p.alive || p.id == owner || p.id == skip || Some(p.team) == owner_team {
                continue;
            }
            let d = (p.pos - pos).length_squared();
            if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                best = Some((d, p.pos));
            }
        }
        best.map(|(_, v)| v)
    }

    /// 从 `origin` 沿单位方向 `dir` 以 `max_dist` 做射线，找最近的圆形障碍/其他玩家（排除 `owner`）。
    ///
    /// 返回命中点（落在该圆表面的位置）。无命中时返回 `None`。
    /// 用于 R3b 闪到墙、以及将来的阻挡判定。
    fn raycast_first(&self, origin: Vec2, dir: Vec2, max_dist: Fix64, owner: u32) -> Option<Vec2> {
        let mut best_t: Option<Fix64> = None;
        for o in self.obstacles.iter() {
            if let Some(t) = ray_circle_hit(origin, dir, o.pos, o.radius) {
                if t <= max_dist && best_t.map(|bt| t < bt).unwrap_or(true) {
                    best_t = Some(t);
                }
            }
        }
        for p in self.players.iter() {
            if !p.alive || p.id == owner {
                continue;
            }
            if let Some(t) = ray_circle_hit(origin, dir, p.pos, p.radius) {
                if t <= max_dist && best_t.map(|bt| t < bt).unwrap_or(true) {
                    best_t = Some(t);
                }
            }
        }
        best_t.map(|t| origin + dir * t) // 命中点（圆表面）
    }

    /// 闪电溅射保留原伤害公式，记账并在本帧自然回血前提交死亡。
    fn lightning_splash_damage(
        &mut self,
        center: Vec2,
        owner: u32,
        base: Fix64,
        radius: Fix64,
        floor: f64,
        exclude_victim: Option<u32>,
    ) -> u32 {
        let mut damage_row = self.damage_matrix.get_mut(owner as usize);
        let mut dealt = Fix64::ZERO;
        let mut deaths = Vec::new();
        let mut rewinds = Vec::new();
        let hits = splash_damage_ex(
            &mut self.players,
            center,
            owner,
            base,
            radius,
            floor,
            self.damage_mult,
            exclude_victim,
            |player, damage| {
                if let Some(total) = damage_row
                    .as_deref_mut()
                    .and_then(|row| row.get_mut(player.id as usize))
                {
                    *total += damage;
                }
                dealt += damage;
                if Self::rewind_from_lethal_hit(player) {
                    rewinds.push(player.id);
                } else if player.hp == Fix64::ZERO {
                    player.alive = false;
                    deaths.push(player.id);
                }
            },
        );
        if self.mode == 3 {
            if let Some(score) = self.avatar_score.get_mut(owner as usize) {
                *score += dealt;
            }
        }
        for victim in deaths {
            self.record_death(victim);
        }
        for id in rewinds {
            self.clear_rewind_links(id);
        }
        hits
    }

    /// 098c Bb → pI → mI：引爆友方火球按火球归属结算，击退从爆心向外。
    fn detonate_lightning_fireball(&mut self, center: Vec2, owner: u32, fireball: Fix64, lightning: Fix64) {
        let radius = Fix64::from_num(230);
        let floor = Fix64::from_num(0.6);
        let damage = (lightning + fireball) * 2 / 3;
        let source = &self.players[owner as usize];
        let source_team = source.team;
        let source_gn = source.gn_factor();
        self.combat_events.push(CombatEvent::Splash { pos: center, radius });

        for victim in 0..self.players.len() {
            let player = &self.players[victim];
            if !player.alive || player.team == source_team {
                continue;
            }
            let offset = player.pos - center;
            let distance_sq = offset.length_squared();
            if distance_sq > radius * radius {
                continue;
            }
            let falloff = Fix64::ONE - (Fix64::ONE - floor) * (distance_sq.sqrt() / radius);
            // pI 的伤害与 mI 的击退系数相乘后，(火球 + 闪电) 的项抵消。
            let mut speed = warlock_ki_knockback(
                player.mana, lightning * falloff, Fix64::ONE, source_gn, player.dmg_taken_mult,
            );
            if player.has_buff(BuffKind::Aegis) && player.item_fx.aegis_kb_reduction > 0.0 {
                speed *= Fix64::from_num(1.0 - player.item_fx.aegis_kb_reduction);
            }
            self.players[victim].push_knockback(offset.normalized() * speed * self.knockback_mult);
            // 延续闪电溅射的成长口径，但通过正式伤害入口处理张力、护盾及死亡。
            self.damage_player_impl(victim as u32, damage * falloff, Some(owner), false);
        }
    }

    /// 在 (pos) 处半径 `radius` 的爆炸：对范围内玩家造成伤害并按中心连线击退。
    /// `exclude_owner`：以自身为中心的 nova（098b S001/S020/S021）不伤施法者。
    /// `denied`：天罚系 nova（S001/S020/S021）的「Denied 断链」模式（098c `mC`/`qC`/`QC`）。
    /// `bomb_force`：击退初速基数（098c 动态击退按受击者 mana 在内部放大，D9）。
    /// 返回被命中的**非施法者**玩家数（098c mC 的 n：鲜血之剑/面具回血按命中敌人数结算）。
    #[allow(clippy::too_many_arguments)]
    fn explode_at(&mut self, pos: Vec2, owner: u32, radius: Fix64, damage: Fix64, bomb_force: Fix64, exclude_owner: bool, denied: DeniedMode, dmg_falloff: DmgFalloff, kb_attn: KbAttn) -> u32 {
        self.explode_at_ex(pos, owner, radius, damage, bomb_force, exclude_owner, denied, dmg_falloff, kb_attn, None)
    }

    /// `explode_at` 内核（§21.1）：额外 `exclude_victim` = **排除直击者**（098c `Iv` 位集语义：`ib`/`Bb`/`Sb` 先把直击者加入 `Iv`，`pI` 再跳过 → 直击者不吃同点 AoE）。
    #[allow(clippy::too_many_arguments)]
    fn explode_at_ex(&mut self, pos: Vec2, owner: u32, radius: Fix64, damage: Fix64, bomb_force: Fix64, exclude_owner: bool, denied: DeniedMode, dmg_falloff: DmgFalloff, kb_attn: KbAttn, exclude_victim: Option<u32>) -> u32 {
        // 纯表现：记录一次爆炸（客户端画扩散圆环）。不参与快照/哈希。
        self.combat_events.push(CombatEvent::Explode { pos, radius });
        let r_sq = radius * radius;
        // 攻方 Gn 系数（灼烧 ×0.1，D7）：循环前取出，避免 iter_mut 借用冲突。
        let owner_gn = self
            .players
            .get(owner as usize)
            .map(|a| a.gn_factor())
            .unwrap_or(1.0);
        // 全局伤害倍率（098c `Gn`，D9）：098c 在统一伤害入口 `hI` 里乘 `Gn[攻方]`，
        // AoE 经 mI→hI 也乘；故这里同样乘上（否则陨石/新星等爆炸不吃倍率）。
        let world_dmg_mult = self.damage_mult;
        // 队伍过滤（098c cn[]，B2）：技能 nova 只伤异队（owner 同队天然排除）。
        let owner_team = self.players.get(owner as usize).map(|p| p.team);
        let mut deaths: Vec<u32> = Vec::new();
        let mut rewinds = Vec::new();
        let mut hit_enemies: u32 = 0;
        let mut hits: Vec<u32> = Vec::new();
        // 098c `hI` 的攻方吸血（`PX(HI,HX*.08*vi)` + 物品 `lifesteal`）：累计对敌造成的伤害后回血。
        let mut dealt_enemy = Fix64::ZERO;
        let mut damage_row = self.damage_matrix.get_mut(owner as usize);
        for p in self.players.iter_mut() {
            if !p.alive
                || (exclude_owner && p.id == owner)
                || Some(p.team) == owner_team
                || Some(p.id) == exclude_victim
            {
                continue;
            }
            let d = p.pos - pos;
            let d_sq = d.length_squared();
            if d_sq <= r_sq {
                // 受伤（记录击杀者）；boost 期间返还一半回血；护甲/法抗折算 + 098c 攻方 Gn（D9）。
                if p.id != owner {
                    p.last_hit_by = Some(owner);
                }
                let mut dmg = {
                    // 距离衰减（098c）：陨石为乘法 `×(1-d/k)`；灾变为加法 `dmg - d/k`。
                    let base = match dmg_falloff {
                        DmgFalloff::Sub(k) => (damage - d_sq.sqrt() / k).max(Fix64::ZERO),
                        _ => damage,
                    };
                    let mut v = base * Fix64::from_num(owner_gn * p.dmg_taken_mult) * world_dmg_mult;
                    if let DmgFalloff::Mul(k) = dmg_falloff {
                        v *= (Fix64::ONE - d_sq.sqrt() / k).max(Fix64::ZERO);
                    }
                    if let DmgFalloff::FloorMul(floor) = dmg_falloff {
                        let t = (Fix64::ONE - d_sq.sqrt() / radius).max(Fix64::ZERO);
                        v *= floor + (Fix64::ONE - floor) * t;
                    }
                    v
                };
                // 守护之盾充能窗口（098c HC 'aegs' buff 5*jn）：受伤减免（I00H 25% / I00I 75%）。
                if p.has_buff(BuffKind::Aegis) && p.item_fx.smite_reduction > 0.0 {
                    dmg *= Fix64::from_num(1.0 - p.item_fx.smite_reduction);
                }
                let net = p.soak_boost(dmg);
                p.hp = (p.hp - net).max(Fix64::ZERO);
                #[cfg(feature = "combat-trace")]
                self.combat_events.push(CombatEvent::Trace { kind: "area_damage", source: Some(owner), subject: p.id, hp_after: Some(p.hp) });
                if p.id != owner {
                    hit_enemies += 1;
                    hits.push(p.id);
                    dealt_enemy += dmg;
                    // 与直击用同一个统计口径：最终伤害修正后、扣血钳制和疾跑返还前。
                    if let Some(total) = damage_row
                        .as_deref_mut()
                        .and_then(|row| row.get_mut(p.id as usize))
                    {
                        *total += dmg;
                    }
                }
                if Self::rewind_from_lethal_hit(p) {
                    rewinds.push(p.id);
                    continue;
                }
                // 098c 挨打回魔（D9 批次1）。
                p.mana += dmg.to_num::<f64>();
                if p.hp == Fix64::ZERO {
                    p.alive = false;
                    deaths.push(p.id);
                }
                // 击退（沿中心连线远离，随距离衰减；走控制/强制速度；击退抗性在 push 内统一折算）
                // nova 自伤不伴随自击退（098c 原版：只有被敌人打中才有击退）。
                if d_sq > Fix64::ZERO {
                    let dist = d_sq.sqrt();
                    // 098c `mI(nr,Vr,HX,lI)`：击退 = 常数 × `lI`（mI 无距离项）。
                    // S001/S021 的 `lI=1-d/1000` 走 `KbAttn::Mul(1000)`；其余为固定系数。
                    let falloff = match kb_attn {
                        KbAttn::Radius => (Fix64::ONE - dist / radius).max(Fix64::from_num(0.2)),
                        KbAttn::Fixed => Fix64::ONE,
                        KbAttn::Mul(k) => (Fix64::ONE - dist / k).max(Fix64::ZERO),
                    };
                    let dir = d.normalized();
                    // nova/爆炸击退走 098c 衰减模型（D8/D9）；初速按受击者 mana 动态放大。
                    let vmana = p.mana;
                    let mut dyn_force = bomb_force.to_num::<f64>() * (100.0 + vmana) / 100.0;
                    // 守护之盾充能窗口：击退减半（098c HC Hn/2）。
                    if p.has_buff(BuffKind::Aegis) && p.item_fx.aegis_kb_reduction > 0.0 {
                        dyn_force *= 1.0 - p.item_fx.aegis_kb_reduction;
                    }
                    p.push_knockback(dir * Fix64::from_num(dyn_force * falloff.to_num::<f64>()) * self.knockback_mult);
                }
            }
        }
        // 先归集伤害，再提交死亡。化身死亡时 record_death 仍可清空该化身的累计值。
        if self.mode == 3 {
            if let Some(score) = self.avatar_score.get_mut(owner as usize) {
                *score += dealt_enemy;
            }
        }
        // 098c `hI` 吸血：攻方按对敌总伤害回血（`vi` 生命精通 8%/级 + 物品 `lifesteal`）。
        if dealt_enemy > Fix64::ZERO {
            if let Some(a) = self.players.get(owner as usize) {
                let (lifesteal, vi) = (a.item_fx.lifesteal, a.mastery[0]);
                let dealt_f = dealt_enemy.to_num::<f64>();
                let heal = dealt_f * lifesteal + dealt_f * 0.08 * vi as f64;
                if heal > 0.0 {
                    if let Some(a) = self.players.get_mut(owner as usize) {
                        if a.alive {
                            a.hp = (a.hp + Fix64::from_num(heal)).min(a.max_hp);
                            // 098c `PX` 内含 `DX(heal/2)`：AoE 吸血同样降张力。
                            a.mana = (a.mana - heal / 2.0).max(0.0);
                        }
                    }
                }
            }
        }
        // 098c 伤害成长（D9）：**只有弹体命中**（JASS `oc`，由 `bv[弹体]` 门控）才 `Gn×1.1`；
        // AoE/新星经 `mI→hI` 结算**不涨 Gn**，故此处不再调用 `on_dealt_damage`。
        // 循环外记账，避免在 iter_mut 借用期间再借 self。
        for victim in deaths {
            self.record_death(victim);
        }
        for id in rewinds {
            self.clear_rewind_links(id);
        }
        // 098c 播报：一次 AoE 命中 ≥ 3 敌人（Hattrick；戴死亡面具则 Vampire）。
        if hit_enemies >= 3 {
            let (pos, vampire) = self
                .players
                .get(owner as usize)
                .map(|p| (p.pos, p.item_fx.scourge_double))
                .unwrap_or((pos, false));
            self.combat_events.push(CombatEvent::MultiHit { owner, pos, vampire });
        }
        // 098c `Denied`（`mC`/`qC`/`QC`）：遍历所有**敌人** gX，若其链锚在施法者身上（`Fv[gX]==ii`）
        // → `aR(gX)` 断其链 + 播报。S020（`qC`）**无条件**；S001/S021 仅当 gX 处于特殊状态
        //（危险地形/风步/凤凰态）。**与半径/命中无关**。
        match denied {
            DeniedMode::Off => {}
            mode => {
                let caster = owner;
                let caster_team = owner_team;
                let arena = self.arena_radius;
                let mut sever_owners: Vec<u32> = Vec::new();
                for pr in self.projectiles.iter() {
                    let ProjectileKind::Tether {
                        owner: o,
                        anchor: TetherAnchor::Player(a),
                        ..
                    } = &pr.kind
                    else {
                        continue;
                    };
                    if *a != caster {
                        continue;
                    }
                    let Some(p) = self.players.get(*o as usize) else { continue };
                    if Some(p.team) == caster_team {
                        continue; // 只断**敌人**挂上来的链
                    }
                    let special = mode == DeniedMode::Unconditional
                        || (p.alive
                            && (p.pos.length() > arena
                                || p.phoenix_remaining > Fix64::ZERO
                                || p.windwalk_state > Fix64::ZERO));
                    if special {
                        sever_owners.push(*o);
                    }
                }
                for o in sever_owners {
                    self.projectiles.retain(|pr| {
                        !matches!(&pr.kind, ProjectileKind::Tether { owner: x, anchor: TetherAnchor::Player(a), .. }
                            if *a == caster && *x == o)
                    });
                    let dpos = self.players.get(caster as usize).map(|p| p.pos).unwrap_or(Vec2::ZERO);
                    self.combat_events.push(CombatEvent::Denied { owner: caster, pos: dpos });
                }
            }
        }
        hit_enemies
    }

    /// 098c `aR(gX)` 的等价：断开 `gX` **自己拥有**的链（`owner==gX`，任意锚点）。
    /// 用于：S006 回溯（`RR`）、S017B 沉默（`AC`）。
    fn sever_links_owned_by(&mut self, owner: u32) -> usize {
        let before = self.projectiles.len();
        self.projectiles.retain(|pr| {
            !matches!(&pr.kind, ProjectileKind::Tether { owner: o, .. } if *o == owner)
        });
        before - self.projectiles.len()
    }

    /// 098c `VR(gX, ER)` 的等价：断开「**锚点为 `gX`**」的链（`Fv[XR]==gX`）。
    /// `any_team=false` 时只断**敌方** owner 挂上来的链（S005/S006/S007 的「挣脱锁链」）；
    /// `true` 时不分队伍。
    fn sever_links_on(&mut self, target: u32, any_team: bool) -> usize {
        let teams: Vec<u8> = self.players.iter().map(|p| p.team).collect();
        let target_team = teams.get(target as usize).copied();
        let before = self.projectiles.len();
        self.projectiles.retain(|pr| match &pr.kind {
            ProjectileKind::Tether { owner, anchor: TetherAnchor::Player(a), .. } => {
                if *a != target {
                    return true;
                }
                if any_team {
                    return false;
                }
                // 同队 owner 保留（只挣脱敌方链）。
                teams.get(*owner as usize).copied() == target_team
            }
            _ => true,
        });
        before - self.projectiles.len()
    }

    /// 死亡判定辅助：场上还存活多少玩家。
    pub fn alive_count(&self) -> usize {
        self.players.iter().filter(|p| p.alive).count()
    }

    /// 098c `CA` 招架（S010 B / `gr`）：风步中的单位**与敌人接触**时（我们以「接触」代 098c 的「被近战攻击」），
    /// 刷新风步（`Xr = 剩余 + 1.5×jn`，封顶 5s）、`gr` 进入 0.5s 冷却（`NA` 恢复），
    /// 并与攻击者**互相击退**（`MI`：攻击者 4.5、自己 2.25，× `100/(100+gn)`）。
    fn process_parry(&mut self, dt: Fix64) {
        let n = self.players.len();
        // `NA`：招架后 0.5s 恢复 `gr`（仅当仍在风步）。
        for i in 0..n {
            if self.players[i].parry_cd > Fix64::ZERO {
                self.players[i].parry_cd = (self.players[i].parry_cd - dt).max(Fix64::ZERO);
                if self.players[i].parry_cd == Fix64::ZERO && self.players[i].windwalk_state > Fix64::ZERO {
                    self.players[i].parry_ready = true;
                }
            }
        }
        for i in 0..n {
            let Some(att) = self.players[i].contact_by_enemy else { continue };
            let ai = att as usize;
            if ai >= n || ai == i {
                continue;
            }
            if self.players[i].windwalk_state <= Fix64::ZERO || !self.players[i].parry_ready {
                continue;
            }
            if self.players[ai].team == self.players[i].team {
                continue;
            }
            // 098c CA 先取消旧的 AA 定时器，再以同一个新时限重挂隐身和 +100 移速。
            let p = &mut self.players[i];
            p.windwalk_state =
                (p.windwalk_state + Fix64::from_num(1.5 * p.jn())).min(Fix64::from_num(5.0));
            p.set_windwalk_buffs(100.0);
            p.parry_ready = false;
            p.parry_cd = Fix64::from_num(0.5);
            // 互相击退（`MI`）：把攻击者推开、自己推开，均乘 `100/(100+gn)`。
            let gn = self.players[ai].gn_factor();
            let scale = Fix64::from_num(100.0 / (100.0 + gn));
            let d = self.players[i].pos - self.players[ai].pos;
            let dir = if d.length_squared() > Fix64::ZERO {
                d.normalized()
            } else {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            };
            // 互相推开（098c `MI(nr,Vr,4.5)`：把对方推离风步者；`MI(Vr,nr,2.25)`：把自己推离对方）。
            // `dir` = 对方 → 风步者；敌人应沿 `-dir` 远离，自己沿 `+dir` 远离。
            self.players[ai].push_knockback(-dir * Fix64::from_num(PARRY_KB_ATTACKER) * scale);
            self.players[i].push_knockback(dir * Fix64::from_num(PARRY_KB_SELF) * scale);
        }
        // 清瞬态（本 tick 的接触记录）。
        for p in self.players.iter_mut() {
            p.contact_by_enemy = None;
        }
    }

    /// For an elimination without respawns, a later victim can still be
    /// credited to an attacker who was already out of the round.
    pub fn eliminated_before(&self, attacker: u32, victim: u32) -> bool {
        self.eliminated_order.iter().take_while(|&&id| id != victim).any(|&id| id == attacker)
    }

    /// 本局结束后的名次：`placement[i]` = 名次 i+1 的玩家 id（1=冠军）。
    ///
    /// 规则：按淘汰先后倒序（先死的名次靠后），最后仍存活的是冠军。
    pub fn placement(&self) -> Vec<u32> {
        let n = self.players.len();
        let mut list: Vec<u32> = self.eliminated_order.clone(); // 先死在前
        list.reverse(); // 改为 最后死在前（冠军在最前）
        // 存活者（未淘汰）：按 id 顺序排在前面（冠军必然是唯一存活者或最后死的）
        let mut alive: Vec<u32> = self
            .players
            .iter()
            .filter(|p| p.alive)
            .map(|p| p.id)
            .collect();
        alive.sort();
        list.splice(0..0, alive);
        // 若仍有玩家未被记录（理论上不会），补齐
        while list.len() < n {
            list.push(u32::MAX);
        }
        list
    }

    /// 098c 助攻判定（`AI`/`Jn` 实证）：对死者伤害**最高且 >0**、且非凶手者 = **唯一助攻者**。
    /// （098c 不是“有过伤害即助攻”，而是取 `Jn[受×12+攻]` 的 argmax；`cI>0` 即计。）
    pub fn assist_damager_of(&self, victim: u32, killer: u32) -> Option<u32> {
        let mut best: Option<(u32, Fix64)> = None;
        for (attacker, row) in self.damage_matrix.iter().enumerate() {
            if attacker == victim as usize || attacker as u32 == killer {
                continue;
            }
            let d = row[victim as usize];
            if d > Fix64::ZERO && best.map(|(_, bd)| d > bd).unwrap_or(true) {
                best = Some((attacker as u32, d));
            }
        }
        best.map(|(id, _)| id)
    }

    /// 掷冰面（098c YC/iA，冰面批）：按 `ice_mode`（0 关/1 随机 50%/2 必有）在场地内生成冰面。
    /// 冰面不被岩浆侵蚀（固定位置），站上滑行（抓地 ×0.25）。
    pub fn roll_ice(&mut self) {
        if self.ice_mode == 0 {
            self.ice.clear();
            return;
        }
        let mut rng = Rng::new(self.round_seed ^ 0x1CE_1CE);
        // 模式 1（随机）：50% 概率无冰；模式 2（必有）：总是生成。
        if self.ice_mode != 2 && rng.next_u64_below(2) == 0 {
            self.ice.clear();
            return;
        }
        // 1-3 个圆冰面（U4：circle brawl 主题；可重叠拼出冰湖）
        let arena = self.arena_radius.to_num::<f64>();
        let n = 1 + rng.next_u64_below(3) as usize;
        self.ice.clear();
        for _ in 0..n {
            let cx = (rng.next_fix().to_num::<f64>() - 0.5) * arena;
            let cy = (rng.next_fix().to_num::<f64>() - 0.5) * arena;
            let r = arena * (0.15 + 0.15 * rng.next_fix().to_num::<f64>());
            self.ice.push((Vec2::new(Fix64::from_num(cx), Fix64::from_num(cy)), Fix64::from_num(r)));
        }
    }

    /// 点位是否在任一冰面圆内。
    pub fn on_ice(&self, pos: Vec2) -> bool {
        self.ice
            .iter()
            .any(|(c, r)| (pos - *c).length_squared() <= *r * *r)
    }

    /// 设置游戏模式（098c nn，B3；每局开始前由调用方设置）。
    pub fn configure_mode(&mut self, mode: u8) {
        self.mode = mode;
    }

    /// 设置基础生命恢复（HP/s）。098c 对应主机常量 `-C9`（`In`，默认 0.5/s）。
    /// 配置收缩参数（房间设置）：
    /// `delay_secs` = 开局延迟基准（实际 ×√存活）；`total_secs` = 满员总时长基准（实际 ×√(存活/初始)）。
    pub fn configure_shrink(&mut self, delay_secs: f64, total_secs: f64) {
        self.shrink_delay_secs = Fix64::from_num(delay_secs.max(0.0));
        self.shrink_total_secs = Fix64::from_num(total_secs.max(0.01));
        // 参考半径取当前半径：设置立即生效，总时长从此刻起算。
        self.shrink_ref_radius = self.arena_radius;
        // 立即按新延迟重置计时器（否则设置要等下一轮才生效）；延迟同样 ×√存活（098c `wo*√sn`）。
        let alive = self.players.iter().filter(|p| p.alive).count().max(1) as f64;
        self.shrink_timer = self.shrink_delay_secs * Fix64::from_num(alive.sqrt());
    }

    /// Seconds until the arena starts shrinking (0 once shrinking). Read-only HUD helper.
    pub fn shrink_remaining_secs(&self) -> f64 {
        self.shrink_timer.to_num::<f64>().max(0.0)
    }

    /// True while the arena is actively shrinking (delay elapsed, radius remains).
    pub fn shrink_is_active(&self) -> bool {
        self.shrink_timer <= Fix64::ZERO && self.arena_radius > Fix64::ZERO
    }

    pub fn configure_regen(&mut self, per_sec: f64) {
        self.base_regen = per_sec;
    }

    /// 配置全局倍率（房间设置）：伤害（098c 设置 2 `Gn`）、击退（设置 3 `Hn`）、
    /// 岩浆伤害（设置 1 `To`，`0` = 关闭）。三者默认均 1.0，不影响原行为。
    pub fn configure_mults(&mut self, damage: f64, knockback: f64, lava: f64) {
        self.damage_mult = Fix64::from_num(damage.max(0.0));
        self.knockback_mult = Fix64::from_num(knockback.max(0.0));
        self.lava_damage_mult = Fix64::from_num(lava.max(0.0));
    }

    /// 配置地形模式（**我们自己的设置**）：柱子 0 关/1 随机/2 必有；冰面同。
    /// 立即重铺（否则要等下一轮）；用 `round_seed` 确定性重建，两端一致。
    pub fn configure_terrain(&mut self, pillar_mode: u8, ice_mode: u8) {
        self.pillar_mode = pillar_mode;
        self.ice_mode = ice_mode;
        let mut rng = Rng::new(self.round_seed);
        self.obstacles.clear();
        _layout_obstacles(&mut self.obstacles, &mut rng, self.arena_radius, self.pillar_mode);
        self.roll_ice();
    }

    /// 每轮角色设置（B3）：化身（模式 3）与国王（模式 4）的 F 槽替换与增益。
    /// - 化身（098c `Bf`，n = 参与人数）：**独占一队**（`cn[FV]=1`，其余 `cn=0` 互为盟友）、
    ///   碰撞半径 50、`Gn ×1.5`、法术时长 ×1.2（jn）、回血 ×(1+n/2)、受击退 ÷(n/1.5)、
    ///   F→灾变 S020（`Vn[FV]` 上 `S001→S020`）。
    /// - 国王：受伤 ×0.9、岩浆 ×0.9（hn/To ×0.9，L12251）、F→虔诚 S021。
    ///
    /// 其余玩家的角色增益全部复位。
    pub fn set_roles(&mut self, avatar: Option<u32>, kings: &[u32]) {
        self.avatar = avatar;
        self.kings = kings.to_vec();
        self.f_override = vec![None; self.players.len()];
        self.round_forced = false;
        for p in self.players.iter_mut() {
            p.dmg_taken_mult = 1.0;
            p.lava_taken_mult = 1.0;
            p.dur_mult = 1.0;
            p.role_kb_mult = 1.0;
            p.role_regen_mult = 1.0;
            p.radius = Fix64::from_num(crate::balance::Balance::default().default_radius);
        }
        if let Some(av) = avatar {
            // 098c `Bf`（化身加冕）实证，n = 参与人数：
            //   `Rv[Xn[FV]]=50`（碰撞半径）、`Gn *= 1.5`、`jn *= 1.2`、
            //   `In *= (1 + n/2)`（回血）、`Hn /= (n/1.5)`（受击退）、
            //   `cn[FV]=1` 且其余人 `cn[i]=0` → **化身独占一队 vs 其余人互为盟友**、
            //   `S001 → S020`（F 槽换灾变）。
            let n = self.players.len().max(1) as f64;
            for p in self.players.iter_mut() {
                p.team = 0;
                // 098c `Bf`：`An[i]=FV` —— 把每个人的「最后伤害者」预设为化身。
                // 效果：岩浆等**环境伤害**的击杀/助攻记在化身头上（化身自己被环境杀则算自杀）。
                p.last_hit_by = avatar;
            }
            if let Some(p) = self.players.get_mut(av as usize) {
                p.team = 1;
                p.radius = Fix64::from_num(50.0);
                p.growth = 1.5;
                p.dur_mult = 1.2;
                p.role_kb_mult = 1.5 / n;
                p.role_regen_mult = 1.0 + n / 2.0;
            }
            self.f_override[av as usize] = Some(SkillId::S020);
        }
        for k in kings {
            if let Some(p) = self.players.get_mut(*k as usize) {
                p.dmg_taken_mult = 0.9;
                p.lava_taken_mult = 0.9;
            }
            if let Some(f) = self.f_override.get_mut(*k as usize) {
                *f = Some(SkillId::S021);
            }
        }
    }

    /// 取走本局统计到的击杀记录（供 meta 层结算），并清空。
    pub fn take_kills(&mut self) -> Vec<(u32, u32)> {
        if self.mode == 2 {
            // The legacy kill view consumes the same events. Deathmatch scorekeeping
            // reads the full records so it can also process unattributed deaths.
            return self.take_deathmatch_deaths().into_iter()
                .filter_map(|death| death.killer.map(|(id, _)| (id, death.victim)))
                .collect();
        }
        std::mem::take(&mut self.kills_this_round)
    }

    pub(crate) fn take_deathmatch_deaths(&mut self) -> Vec<DeathmatchDeath> {
        std::mem::take(&mut self.deathmatch_deaths)
    }

    /// 本局是否已结束：存活者全属同一队（098c iI）——FFA（各为一队）下等价于
    /// 「只剩 0 或 1 名存活」。试验场永不判结束。
    pub fn round_over(&self) -> bool {
        // Deathmatch players respawn. Its only normal finish condition is the score target.
        if self.sandbox || self.mode == 2 {
            return false;
        }
        if self.round_forced {
            return true;
        }
        // In Last Survivor, a scheduled revival can bring an opponent back.
        if self.mode == 5 && self.players.iter().any(|p| !p.alive && p.respawn_at.is_some()) {
            return false;
        }
        let mut alive = self.players.iter().filter(|p| p.alive);
        alive.next().is_none_or(|first| alive.all(|p| p.team == first.team))
    }

    /// 本轮获胜方成员（存活者全体；全员死光=平局返回空）。仅在 `round_over()` 后有意义。
    pub fn round_winners(&self) -> Vec<u32> {
        self.players.iter().filter(|p| p.alive).map(|p| p.id).collect()
    }

    /// 重置为可开始下一小局（清空本局状态、重设玩家满血与初始位置）。
    /// 调用方需在结算完成后调用。
    pub fn reset_round(&mut self) {
        // 掷下一轮角色（化身=上轮伤害最高者；国王=每队随机）——必须在清矩阵前。
        self.roll_roles();
        self.eliminated_order.clear();
        self.kills_this_round.clear();
        self.deathmatch_deaths.clear();
        for row in self.damage_matrix.iter_mut() {
            for v in row.iter_mut() {
                *v = Fix64::ZERO;
            }
        }
        self.projectiles.clear(); // 清掉上轮遗留的飞行物/延时区域
        self.arena_radius = Fix64::from_num(Balance::start_radius_for(self.players.len() as u32));
        self.shrink_ref_radius = self.arena_radius;
        self.time = Fix64::ZERO;
        // All World players respawn below. Scale the delay by the new round's
        // roster, as on the first round, even if some players died last round.
        let round_players = self.players.len().max(1) as f64;
        self.shrink_timer = self.shrink_delay_secs * Fix64::from_num(round_players.sqrt());
        // 冰面（冰面批）
        self.roll_ice();
        // 每轮推进布局种子 → 下一小局的柱子配置与上一轮不同（联机下两端 world 同步此字段，确定性一致）。
        // 用简单递增而非 LCG：LCG 在 2^64 上存在短周期点（如 20260812 经两次递推回到自身），
        // 递增保证每次严格不同（无回绕时）。Rng::new 为单射，不同 seed ⇒ 不同布局。
        self.round_seed = self.round_seed.wrapping_add(1);
        let mut rng = Rng::new(self.round_seed);
        // 把玩家放回出生环（0.6*arena 等分 + 整体随机旋转），与 World::new 初始布局一致。
        let spawn_rot = Fix64::from_num(std::f64::consts::TAU) * rng.next_fix();
        let n = self.players.len().max(1) as f64;
        for (id, p) in self.players.iter_mut().enumerate() {
            p.reset_state();
            let r = self.arena_radius * Fix64::from_num(0.6);
            let angle = spawn_rot
                + Fix64::from_num(std::f64::consts::TAU) * Fix64::from_num(id as f64 / n);
            p.pos = Vec2::new(r * crate::fix::cos(angle), r * crate::fix::sin(angle));
        }
        self.obstacles.clear();
        _layout_obstacles(&mut self.obstacles, &mut rng, self.arena_radius, self.pillar_mode);
        // 应用本轮角色（化身/国王 buff 与 F 槽替换）
        let (av, kings) = (self.pending_avatar, self.pending_kings.clone());
        self.set_roles(av, &kings);
    }

    /// 掷下一轮角色（reset_round 开头、清伤害矩阵前调用）：
    /// - 模式 3 化身 = 上一轮伤害最高者（无伤害数据时随机）。
    /// - 模式 4 国王 = 每队随机一人（确定性 rng：round_seed^round_number）。
    fn roll_roles(&mut self) {
        match self.mode {
            3 => {
                // 098c `fI`：取**累计伤害积分**最大者（`if Xr<JV[i]` → 平局保留最早者 = id 最小）。
                // 全为 0（首轮或全员未输出）→ 随机（对应 098c `Bf` 的 `FV=HR()` 随机分支）。
                let mut best: Option<(u32, Fix64)> = None;
                for (i, score) in self.avatar_score.iter().enumerate() {
                    if let Some(p) = self.players.get(i) {
                        if *score > Fix64::ZERO && best.map(|(_, b)| *score > b).unwrap_or(true) {
                            best = Some((p.id, *score));
                        }
                    }
                }
                self.pending_avatar = match best {
                    Some((id, _)) => Some(id),
                    None => {
                        let mut rng = Rng::new(self.round_seed ^ 0xA9_8C_11_22);
                        let n = self.players.len() as u64;
                        self.players.get(rng.next_u64_below(n) as usize).map(|p| p.id)
                    }
                };
            }
            4 => {
                let mut rng = Rng::new(self.round_seed ^ (self.round_number as u64).wrapping_mul(0x9E37));
                let mut teams: Vec<u8> = self.players.iter().map(|p| p.team).collect();
                teams.sort_unstable();
                teams.dedup();
                self.pending_kings.clear();
                for t in teams {
                    let cands: Vec<u32> = self.players.iter().filter(|p| p.team == t).map(|p| p.id).collect();
                    if !cands.is_empty() {
                        let pick = rng.next_u64_below(cands.len() as u64) as usize;
                        self.pending_kings.push(cands[pick]);
                    }
                }
            }
            _ => {}
        }
    }

    /// 测试钩子：手动掷角色（正常流程由 reset_round 内部调用）。
    #[cfg(test)]
    pub(crate) fn roll_roles_for_test(&mut self) {
        self.roll_roles();
    }

    /// 某玩家本轮造成的总伤害（伤害矩阵行和；化身计分用）。
    pub fn round_damage_of(&self, id: u32) -> f64 {
        self.damage_matrix
            .get(id as usize)
            .map(|row| row.iter().map(|v| v.to_num::<f64>()).sum())
            .unwrap_or(0.0)
    }
}

/// 用确定性 RNG 布柱子（圆形障碍）：在场地内圈的一个圆环上**基本均匀**分布。
///
/// “每轮不同”来自三处随机：整环随机旋转、环半径小幅波动、每根半径随机；
/// 但保持等分角距 + 小抖动，因此仍是明显的环状均匀分布。
/// 等分角距足够大，天然保证柱子之间不重叠（最小圆心距 ≫ 半径和），
/// 且环半径上限使柱子不碰玩家出生环（arena*0.6）、也不出界。
/// 每轮柱子数量随机（0~5，可为 0 = 无柱子）。
fn _layout_obstacles(out: &mut Vec<Obstacle>, rng: &mut Rng, arena_radius: Fix64, mode: u8) {
    // `mode` 是**我们自己的设置**（非 098c）：0=关闭；1=随机（每轮 0~5 根，可无）；2=每局必有（1~5 根）。
    if mode == 0 {
        return;
    }
    let count = if mode == 2 {
        1 + rng.next_u64_below(5) as usize
    } else {
        rng.next_u64_below(6) as usize
    };
    if count == 0 {
        return;
    }
    // 环半径围绕 0.4*arena 小幅波动（0.36~0.44），决定整环大小。
    let ring_r = arena_radius * (Fix64::from_num(0.36) + rng.next_fix() * Fix64::from_num(0.08));
    // 整环随机旋转 → 每轮布局都不同，但仍保持环状均匀。
    let rot = Fix64::from_num(std::f64::consts::TAU) * rng.next_fix();
    // 每根柱子相对等分角的小抖动（保持“基本均匀”）。
    let jitter = Fix64::from_num(0.15);
    // 柱子半径：与玩家（碰撞 32）相近的小幅波动 24~40（旧相对比例 1.1~1.6 × 碰撞因子 16，
    // 2026-09-05 用户确认「柱子大小应和玩家差不多、保留小幅随机波动」）。
    let min_r = Fix64::from_num(24.0);
    let max_r = Fix64::from_num(40.0);
    for i in 0..count {
        let base = rot
            + Fix64::from_num(std::f64::consts::TAU) * Fix64::from_num(i as f64 / count as f64);
        let angle = base + (rng.next_fix() - Fix64::from_num(0.5)) * jitter * Fix64::from_num(2);
        let pos = Vec2::new(ring_r * crate::fix::cos(angle), ring_r * crate::fix::sin(angle));
        let r = min_r + (max_r - min_r) * rng.next_fix();
        let mut ob = Obstacle::new(pos, r.to_num::<f64>());
        ob.id = i as u32; // 每轮序号 0..count-1（两端同 seed ⇒ 同 id）
        out.push(ob);
    }
}

/// 执行一位玩家施法完成后产生的效果。
///
/// `queue` 中 `u32` 为玩家索引（当前阶段玩家索引 == id）。
/// 效果可能是：瞬移 / 加速 / 生成 Projectile 等。
fn execute_effects(world: &mut World, queue: &[(u32, SkillId, Option<Vec2>)]) {
    for &(idx, id, target) in queue {
        world.players[idx as usize].apply_phoenix_cast_tension();
        // B4 形态切换：按施法者的形态位取 A/B 定义
        let alt = world.players.get(idx as usize).map(|p| p.form_of(id)).unwrap_or(false);
        let def = DefTable::def_for(id, alt);
        let caster_level = {
            let p = &world.players[idx as usize];
            p.skill_level(id)
        };
        let stats = def.stats_at(caster_level);
        // 098c 时间精通（R00Y ei，B1）：法术持续/射程 +10%/级，火球系（S000/S003/S004）+15%/级。
        let ei = world.players[idx as usize].mastery[2] as f64;
        let ei_mult = |heavy: bool| 1.0 + if heavy { 0.15 } else { 0.1 } * ei;

        match def.effect {
            SkillEffect::Boost { duration } => {
                // C1 疾跑：开启生命偷取 buff（受击返半 + 移速成长），持续 duration。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    p.add_buff(BuffKind::Boost, duration.to_num::<f64>().max(0.01));
                }
            }
            SkillEffect::ReflectShield { duration } => {
                // C2 护盾：开启反弹 buff（不吸收，撞上来的弹体/玩家被镜向反射）。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    p.add_buff(BuffKind::Reflect, duration.to_num::<f64>().max(0.01));
                }
            }
            SkillEffect::Bullet { speed, damage, radius, range } => {
                // 直射弹：朝目标方向飞出（无目标时朝当前朝向，这里给正 X 用占位）。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Bullet {
                            dir,
                            speed,
                            damage,
                            radius,
                            remaining: range,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Warlock098b { proj, speed, radius, life, kb_ji, ignite, blast, count, spread_step, on_hit } => {
                // 098b 名册弹体（M2 批次A 扩展：blast AoE/锥形连发）。
                // gx/点燃总量走 stats（growth.damage/extra 已按等级求值）；
                // 命中结算统一走 KI/FI（FI 伤害=gx×Gn×hn，KI 击退=DAMAGE_BASE×gx×JI）。
                let ppos = world.players[idx as usize].pos;
                // 时间精通：弹体寿命（=射程）缩放，火球三系权重 1.5（JASS ev=(1+.15ei) 等）。
                // ── 098c 弹体寿命（=射程）与时间精通 `ei`（R00Y）的权重，逐技能取 JASS `ev=` 原文：──
                // · S000 火球 `Ab`：`ev[Nb]=(1+.1*ei)` → **+10%/级**
                // · S003 追踪 `Pb`：`ev=4.5*(1+1.5*.1*ei)` → **+15%/级**
                // · S004 回旋镖 `Ub`：出程距离 `zb=800*(1+1.5*.1*ei)` → **+15%/级**
                let mut life = life * Fix64::from_num(ei_mult(matches!(
                    id,
                    crate::skill::SkillId::S003 | crate::skill::SkillId::S004
                )));
                // S016 弹跳弹：单跳射程 = max_distance（098c Range 900→1950），换算飞行时间 = range/speed。
                // 098c `Gc`：`ev=(750+150L)*(1+.1*ei)/900`，即射程**含时间精通 ei**（重定向 `Fc` 同样按 ei 重算）。
                if proj == crate::skill::W098bProjKind::Bounce {
                    life = stats.max_distance / speed * Fix64::from_num(ei_mult(false));
                }
                // S008 陨石（098c iB）：speed = 点击距离/1.35（变速度，1.35s 命中；非固定 400）。
                let mut speed = speed;
                if id == crate::skill::SkillId::S008 && !alt {
                    let d = target.map(|t| (t - ppos).length()).unwrap_or(Fix64::ZERO);
                    if d > Fix64::ZERO {
                        speed = d / Fix64::from_num(1.35);
                    }
                }
                // S009·目标形态（098c `GB` 12314 A 分支）：`hB=700*(1+.1*ei)`，`ev=min(点击距离,hB)/700`
                // → 飞抵点击点就碎（`Gv=yi=DB` 调 `dB` 喷碎片）。**射程上限 700×(1+.1ei)**（之前没封顶）。
                if id == crate::skill::SkillId::S009 && !alt {
                    if let Some(t) = target {
                        let dist = (t - ppos).length();
                        let cap = Fix64::from_num(700.0 * (1.0 + 0.1 * ei));
                        let d = dist.min(cap);
                        if speed > Fix64::ZERO {
                            life = d / speed;
                        }
                    }
                }
                // S009·区域形态（098c `GB` B 分支，`Da[ri]` 为真）：速度 **280/s**，
                // `ev=hB/280 = 2.5*(1+.1ei)` 秒；半径 50；`xv=1`；`jv=Ui=cB` 每 0.12s 螺旋喷小子弹。
                if id == crate::skill::SkillId::S009 && alt {
                    speed = Fix64::from_num(280.0);
                    life = Fix64::from_num(2.5 * (1.0 + 0.1 * ei));
                }
                // S014 汲取（098c `ac` 13263）：
                //   A（`vc` 13308）：射程 = `Xr=(1+.1*ei[ri])*700`，`ev=Rr/700`（`Rr`=到点击点的距离，
                //      若 Rr>Xr 则取 Xr）→ **飞到点击点就到期**，由 `Gv=Mi=rc`（13173）触发「拐弯」重定向。
                //   B（`oc` 13346）：**首段寿命 = `(1+.1*ei)*.12`**（0.12s ≈ 108 距离），
                //      到期由 `Gv=pi=ic`（13242）置 `bv/Nv=true` 并续命 `(1+.1*ei)` 秒，次段到期才销毁。
                if id == crate::skill::SkillId::S014 {
                    let eim = 1.0 + 0.1 * ei;
                    if !alt {
                        if let Some(t) = target {
                            let range = (t - ppos).length().min(Fix64::from_num(700.0 * eim));
                            if speed > Fix64::ZERO {
                                life = range / speed;
                            }
                        }
                    } else {
                        life = Fix64::from_num(0.12 * eim);
                    }
                }
                // S013A 换位（098c `MB` 6467）：`ev = min(点击距离, 900*(1+.1*ei))/1700 + .03`
                //   → 飞到**点击点**（=落点）；未命中时 `KB`(`Gv=si`) 把施法者搬过去（见 `step_projectiles` 到期处理）。
                if id == crate::skill::SkillId::S013 && !alt {
                    if let Some(t) = target {
                        let cap = Fix64::from_num(900.0 * (1.0 + 0.1 * ei));
                        let d = (t - ppos).length().min(cap);
                        if speed > Fix64::ZERO {
                            life = d / speed + Fix64::from_num(0.03);
                        }
                    }
                }
                // 远程精通（xi，R00I）：`xi>0` 时火球**被打掉**（命中/撞柱 → `IA` → `Jv=Xb`/`Ob`）在命中点做 AoE：
                //   半径 `pe*(1+.12xi)`（`pe=$A0`=160，`sI` 7204）、衰减 `×(0.15xi+(1-0.15xi)*(1-d/r))`（`pI` 7153）。
                //   **到寿不炸**（`Gv=Ei=Rb` 只销毁）→ 由 `blast_on_expiry=false` 与命中分支的“总是炸”配合实现。
                let (blast, blast_floor) = if id == crate::skill::SkillId::S000 {
                    fireball_blast(world.players[idx as usize].mastery[1])
                } else if id == crate::skill::SkillId::S008 && alt {
                    // S008B 岩浆（098c `EB` 11792）：`qI=sqrt(128+40xi+Rv)/14.142*200`，`tI` 的 `QI=.5`。
                    (
                        Some(magma_blast_radius(radius, world.players[idx as usize].mastery[1])),
                        Fix64::from_num(0.5),
                    )
                } else if id == crate::skill::SkillId::S003 {
                    // S003 追踪弹（098c `lb` 10961 的 `tI(nr, kb(nr), 1.3, 200*.39*√(14+xi))`）：
                    // 命中**术士**时本体不直伤，而是以弹体为中心的 AoE（半径 `78*√(14+xi)`，
                    // `tI` 的地板 `QI=.5`），伤害 = `kb(nr)`（随飞行时间增长，见命中分支）。
                    let xi = world.players[idx as usize].mastery[1] as f64;
                    let r = 78.0 * (14.0 + xi).sqrt();
                    (Some(Fix64::from_num(r)), Fix64::from_num(0.5))
                } else {
                    (blast, Fix64::ZERO)
                };
                // Homing：锁定「点击处最近敌人」（098b S003 语义，复用 Missile 原型的锚点搜索）。
                let homing_target = if proj == crate::skill::W098bProjKind::Homing {
                    let anchor = target.unwrap_or(ppos);
                    world
                        .nearest_other_enemy(anchor, idx)
                        .and_then(|epos| world.players.iter().find(|q| q.alive && q.pos == epos).map(|q| q.id))
                } else {
                    None
                };
                let dir = match target {
                    Some(t) => {
                        let d = t - ppos;
                        if d.length() > Fix64::ZERO {
                            d.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        }
                    }
                    None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                };
                // S003 追踪弹（098c `Pb` 11285）：继承施法者**前向**速度分量
                //   `Qb = dx*Q[ii]+dy*S[ii]`，取 `max(0,·)`；`bO(Nb, 900*.03 + Qb, …)`
                //   ⇒ 弹速（每秒）= `900 + 前向速度`。施法者前冲时弹速更快。
                if id == crate::skill::SkillId::S003 {
                    let cvel = player_velocity(&world.players[idx as usize]);
                    speed += cvel.dot(dir).max(Fix64::ZERO);
                }
                // 回旋镖（S004，098c Ub）：出程距离 = 点击距离 clamp[300, 800×(1+0.15×时间精通)]，
                // 前向 1500/s 匀减速到出程点归零后回程。life 由固定射程(1.6×speed)改为「出程+回程」总时长兜底。
                let boomerang_out_dist = if proj == crate::skill::W098bProjKind::Boomerang {
                    let click = target.map(|t| (t - ppos).length()).unwrap_or(Fix64::from_num(800.0));
                    let ei = world.players[idx as usize].mastery[2] as f64;
                    let maxd = Fix64::from_num(800.0 * (1.0 + 0.15 * ei));
                    let od = click.clamp(Fix64::from_num(300.0), maxd);
                    // 098c `ev = -wb/yb`：前向减速到 0 的时间 = 2·od/speed（不是往返双倍）；
                    // 结算在此时刻（`oB`）。+0.05 帧容差。
                    life = od * Fix64::from_num(2.0) / speed + Fix64::from_num(0.05);
                    od
                } else {
                    life * speed
                };
                // 火球法杖（M3 2c，I00D）：持杖者 S000 火球直伤改 5.5+0.5×L、点燃总量改 3+0.5×L。
                let (gx, ignite_total, staff_blast, ignite_dur) = if world.players[idx as usize].item_fx.fireball_burn
                    && id == crate::skill::SkillId::S000
                {
                    let lv = caster_level as f64;
                    // 098c `Ab`：火球**发射时**用 `lO(...,7251,..)` 判定是否在 `LC` 窗口内 →
                    //   窗口内 `Eb`：点燃总量 `6*(1.2+.2L)` = `stats.extra`(=`2.5*(1.2+.2L)`) × **2.4**、时长 `5*jn`；
                    //   否则 `ab`：基线总量 `stats.extra`、时长 2.5s（`debuff_dur` 留 0，由下方 `.max(2.5)` 兜底）。
                    let (ignite, dur) = if world.players[idx as usize].has_buff(BuffKind::FireStaffWindow) {
                        let jn = world.players[idx as usize].jn();
                        (Some(stats.extra * Fix64::from_num(2.4)), Some(Fix64::from_num(5.0 * jn)))
                    } else {
                        (Some(stats.extra), None)
                    };
                    (
                        Fix64::from_num(5.0 + 0.5 * lv),
                        ignite,
                        Some(Fix64::from_num(4.8 + 0.6 * lv)),
                        dur,
                    )
                } else {
                    (stats.damage, ignite, None, None)
                };
                // 陨石（S008A，098c `iB`/`oB`）：**无飞行弹体**——2D 原生化为「落点定时爆炸」。
                // 1.35s 后在点击点炸开：半径 `210×√(1+.25×远程精通)`；伤害 `(12+2L)×(1 - d/(400+40xi))`；
                // 同队（含施法者本人）免疫由 AOE 的队伍过滤保证。
                if id == crate::skill::SkillId::S008 && proj == crate::skill::W098bProjKind::Straight {
                    let ppos = world.players[idx as usize].pos;
                    let dir_v = match target {
                        Some(t) => {
                            let dd = t - ppos;
                            if dd.length() > Fix64::ZERO {
                                dd.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    let landing = target.unwrap_or(ppos + dir_v * Fix64::from_num(800.0));
                    let xi = world.players[idx as usize].mastery[1] as f64;
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::DelayedBlast {
                            radius: Fix64::from_num(210.0 * (1.0 + 0.25 * xi).sqrt()),
                            damage: stats.damage,
                            kb_ji,
                            falloff_denom: Fix64::from_num(400.0 + 40.0 * xi),
                            remaining: Fix64::from_num(1.35),
                        },
                        pos: landing,
                        alive: true,
                    });
                    continue;
                }
                // S017B 双生弹（098c `CC`）：从施法者**后方 210** 生成两枚（方向 = 瞄准 ±1 个 `spread_step`)，
                // speed 900、寿命 `((min(Rr,900(1+.1ei))+210)/900)*1.04675`、半径 23、**只与其他弹体碰**
                //（`Av[+1]=false Av[+2]=true Av[+3]=false`）。撞击或到期时由 `TwinSilence` 处理。
                if id == crate::skill::SkillId::S017 && alt {
                    let ei = world.players[idx as usize].mastery[2] as f64;
                    let rr = target.map(|t| (t - ppos).length().to_num::<f64>()).unwrap_or(0.0);
                    let rr = rr.min(900.0 * (1.0 + 0.1 * ei));
                    let twin_life = Fix64::from_num(((rr + 210.0) / 900.0) * 1.046_751_601);
                    let origin = ppos - dir * Fix64::from_num(210.0);
                    // Reuse the first ID absent from this owner's live endpoints;
                    // even an orphan keeps its ID reserved until it disappears.
                    let pair_id = (0..u32::MAX).find(|id| {
                        !world.projectiles.iter().any(|p| {
                            p.alive && p.owner == idx && p.kind.twin_pair_id() == Some(*id)
                        })
                    });
                    for s in [-1.0_f64, 1.0_f64] {
                        let d = crate::fix::rotate_ccw(dir, Fix64::from_num(0.3 * s));
                        world.projectiles.push(Projectile {
                            owner: idx,
                            kind: ProjectileKind::W098b {
                                proj: crate::skill::W098bProjKind::Straight,
                                vel: d * speed,
                                speed,
                                radius,
                                remaining: twin_life,
                                life: twin_life,
                                gx: Fix64::ZERO,
                                pillar_dmg: Fix64::ZERO,
                                kb_ji: Fix64::ZERO,
                                ignite: None,
                                blast: None,
                                target: pair_id,
                                bob_phase: BoomerangPhase::Out,
                                on_hit: crate::skill::W098bOnHit::TwinSilence,
                                debuff_dur: stats.duration,
                                lateral: Fix64::ZERO,
                                forward_dir: d,
                                out_dist: Fix64::ZERO,
                                burst: 0,
                                emit_cooldown: Fix64::ZERO,
                                emit_angle: 0.0,
                                col_mask: W098B_COL_MISSILE, // 只与其他弹体碰（Av[+2]）
                                pillar_bounce: false,
                                pillar_rest: Fix64::ZERO,
                                lightning_dmg: Fix64::ZERO,
                                weaken_armed: false,
                                blast_dmg: Fix64::ZERO,
                                blast_floor: Fix64::ZERO,
                                blast_on_expiry: false,
                                is_fireball: false,
                                class: ProjClass::Twin,
                                direct_dmg: None,
                                chase: None,
                                s009_role: S009_ROLE_NONE,
                            },
                            pos: origin,
                            alive: true,
                        });
                    }
                    continue;
                }
                // 连发（count>1）：以施法方向为中心、±spread_step 对称扇出（火焰喷射锥形 5 道）。
                let half = (count.max(1) as i64 - 1) / 2;
                for k in -half..=half {
                    let ang = Fix64::from_num(spread_step) * Fix64::from_num(k);
                    let d = crate::fix::rotate_ccw(dir, ang);
                    // 回旋镖横向侧偏 ±300/s（098c Wb，左右交替）；初速 = 前向 speed + 横向 lateral（098c Ub）。
                    let (lat_val, vel_val) = if proj == crate::skill::W098bProjKind::Boomerang {
                        let side = if world.players[idx as usize].boomerang_side { 1.0 } else { -1.0 };
                        world.players[idx as usize].boomerang_side = !world.players[idx as usize].boomerang_side;
                        let lat = Fix64::from_num(side * 300.0);
                        let perp = Vec2::new(-d.y, d.x);
                        (lat, d * speed + perp * lat)
                    } else {
                        (Fix64::ZERO, d * speed)
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::W098b {
                            proj,
                            vel: vel_val,
                            speed,
                            radius,
                            remaining: life,
                            life,
                            gx,
                            // S008B 岩浆撞柱固定 `10+2L`（098c `VB` 柱分支）；其余弹体 = `gx`。
                            pillar_dmg: if id == crate::skill::SkillId::S008 && alt {
                                Fix64::from_num(10.0 + 2.0 * caster_level as f64)
                            } else if id == crate::skill::SkillId::S009 && !alt {
                                // 098c `GB` A 父弹 `hv=Wi=FB`：撞柱 `mI(nr,Vr,3,1.4)` → 固定 3 伤 + 销毁。
                                Fix64::from_num(3.0)
                            } else if id == crate::skill::SkillId::S009 && alt {
                                // 098c `GB` B 父弹**无 `hv`**：撞柱只由柱的 `IN`→`WA` 反射，**不伤柱**。
                                Fix64::ZERO
                            } else {
                                gx
                            },
                            kb_ji,
                            // 点燃总量随施法等级（growth.extra = 6+1.5×L；effect.ignite 仅作开关+L1 基准）。
                            ignite: ignite_total,
                            blast,
                            target: if on_hit == crate::skill::W098bOnHit::CarrySelf { Some(idx) } else { homing_target },
                            bob_phase: BoomerangPhase::Out,
                            on_hit,
                            // 火法杖窗口内的火球点燃时长 `5*jn`（`Eb`）；其余按技能定义。
                            debuff_dur: ignite_dur.unwrap_or(stats.duration),
                            // 回旋镖横向侧偏速度（见上方 lat_val；非回旋镖恒 0）。
                            lateral: lat_val,
                            forward_dir: dir,
                            out_dist: boomerang_out_dist,
                            // S009 发射器节奏由 `s009_role` 决定：A 父弹到点分碎片、B 父弹每 0.18s 喷侧弹。
                            burst: 0,
                            emit_cooldown: if id == crate::skill::SkillId::S009 && alt {
                                Fix64::from_num(0.18)
                            } else {
                                Fix64::ZERO
                            },
                            emit_angle: 0.0,
                            // 逐弹碰撞掩码（098c `Av`）：**S009 A 父弹 = 三态全开（`Av[+1/+2/+3]`，会撞柱、被柱挡下销毁）**；
                            // **S009 B 父弹 = 仅障碍（`Av[+3]`，撞柱以 `xv=1` 反弹）**；其余见 `w098b_col_mask`。
                            // 098c `Av` 掩码（见 `w098b_col_mask`，含 S004/S009/S013/S017B/S019 的逐一核对）。
                            col_mask: w098b_col_mask(id, alt),
                            s009_role: if id == crate::skill::SkillId::S009 && !alt {
                                S009_ROLE_A_PARENT
                            } else if id == crate::skill::SkillId::S009 && alt {
                                S009_ROLE_B_PARENT
                            } else {
                                S009_ROLE_NONE
                            },
                            // 098c `xv>0` 的技能弹体撞柱**反弹**；其余（默认 `xv=-1`）被柱挡下消失。
                            // 见 `skill::pillar_bounce_for`（依据 JASS 的 `set xv[Nb]=…` 集合）。
                            // S009 ·区域（B）形态的父弹 `GB` 设 `xv=1`（A 形态不设 → 被柱挡）；
                            // 碎片（下方生成）也 xv=1。技能级 `pillar_restitution(S009)` 只反映默认，故此处先行。
                            pillar_bounce: crate::skill::pillar_bounce_for(id) || (id == crate::skill::SkillId::S009 && alt),
                            pillar_rest: if id == crate::skill::SkillId::S009 && alt {
                                Fix64::ONE
                            } else {
                                crate::skill::pillar_restitution(id)
                            },
                            // 红链闪电伤害（098c `sc`：仅 S019B 用，其余 0）。
                            lightning_dmg: if on_hit == crate::skill::W098bOnHit::RedChain { stats.extra } else { Fix64::ZERO },
                            // S014B（削弱）：`bv`/`Nv` 两位初始为 false（098c 生成时 `set Nv[Nb]=false`，`bv` 默认 false）。
                            weaken_armed: false,
                            // S000 火球：AoE 地板 `0.15×xi`；**只在“被打掉时”炸**（`Jv=Xb`），到寿不炸（`Gv=Rb`）。
                            // S008B 岩浆：地板 0.5；到寿也炸（`Gv=ba`）。具体值在生成处按技能写入。
                            blast_floor,
                            blast_dmg: staff_blast.unwrap_or(gx),
                            blast_on_expiry: id == crate::skill::SkillId::S008 && alt,
                            is_fireball: id == crate::skill::SkillId::S000,
                            // S005 反射类别（098c `Ev`，见 `proj_class`）：回旋镖反射转回程；岩浆/链弹/双生弹反射保留归属；S018 不反射；其余反射改归属。
                            class: proj_class(id, alt, proj, on_hit),
                            // 098c `FB`(12220)：S009 父弹命中固定 `3`（`mI(nr,Vr,3,1.4)`）；
                            // 碎裂出的碎片仍用分级的 `gx`（`2.5+.5*L`，上方 spawn 处传 `*gx`）。
                            direct_dmg: if id == crate::skill::SkillId::S009 {
                                Some(Fix64::from_num(3.0))
                            } else {
                                None
                            },
                            // S016 弹跳弹的每帧制导目标在首次重定向（`Fc`）时置位；此处无。
                            chase: None,
                        },
                        // S003 追踪弹：从施法者前方 `qb = 2 + Rv[施法者] + Cr` 处生成（098c `Pb` 11215）
                        // ——不影响则会**生成瞬间就碰到施法者自己**（因为它的 `bv=true` 允许自撞）。
                        pos: if proj == crate::skill::W098bProjKind::Homing {
                            ppos + dir * (Fix64::from_num(2.0) + world.players[idx as usize].radius + radius)
                        } else {
                            ppos
                        },
                        alive: true,
                    });
                }
            }
            SkillEffect::W098bNova { kind, radius, kb_ji } => {
                // 098c AoE nova（M2 批次D）：以自身为中心，复用 explode_at（敌 250 伤）。
                // 098c mC→FX(ii,cX) 实证 + 用户文档「包括自己！」：**nova 对施法者自身也扣血**，
                // 但 FX 有 0.5 HP 下限（不可自杀）；自伤无自击退。
                let ppos = world.players[idx as usize].pos;
                // 098c `LC`（`mC`/`qC`/`QC` 开头 `if iV[$D] then call LC(ri,ii)`）：持火法杖（`I00D`
                // = `fireball_burn`）施放**任一 nova**（S001/S020/S021）→ 开「7251 窗口」`4*jn` 秒。
                // 窗口在火球**发射**时（`Ab` 里的 `lO(...)`）被读取，决定命中处理器 `ab`/`Eb`。
                if world.players[idx as usize].item_fx.fireball_burn {
                    let p = &mut world.players[idx as usize];
                    p.add_buff(BuffKind::FireStaffWindow, 4.0); // `add_buff` 内部乘 `jn` → `4*jn`
                }
                // 鲜血之剑（098c I00F/I00G）：天罚伤害平加 +1/+2（mC 实证 cX = 10 + Zr）。
                let gx = stats.damage + Fix64::from_num(world.players[idx as usize].item_fx.smite_bonus);
                // 熔岩靴激活（098c I00J-L「熔岩上天罚后激活」，M5/D8）：站熔岩 + 持靴 + CD 到期
                // → 挂 LavaShield（87.5% 抵抗 3/4/5s）；CD 25s 在 step tick 递减。
                // 098c `nV && TerrainType(施法者)==qa[ja]`（= 熔岩靴充能就绪 & 站在危险地形/圈外岩浆）
                // → 触发 `kC`。**三个 nova 都有此分支**（`mC`/`qC`/`QC`）。
                let mut lava_shield_fired = false;
                if ppos.length_squared() > world.arena_radius * world.arena_radius {
                    let p = &mut world.players[idx as usize];
                    if p.lava_boot_cd <= Fix64::ZERO
                        && p.item_fx.lava_resist_secs > 0.0
                        && !p.has_buff(BuffKind::LavaShield)
                    {
                        p.add_buff(BuffKind::LavaShield, p.item_fx.lava_resist_secs);
                        p.lava_boot_cd = Fix64::from_num(25.0);
                        lava_shield_fired = true;
                    }
                }
                // 098c FX 自伤（`mC`/`qC`/`QC` 顺序：**FX 在前、AoE/`DX` 在后**）——
                // 先扣施法者 HP（下限 0.5，不可自杀），再算 AoE（否则满血时吸血被 `max_hp` 截断）。
                // `mC`/`QC`：`if <kC> then ... else FX ... endif` → **kC 异或 FX**（激活了 kC 就免自伤）；
                // `qC`(S020)：`if <kC> then kC endif` 后 **无条件 `FX(ii,20)`** → 两者都做（原图不一致，以代码为准）。
                let fx_applies = !(lava_shield_fired && kind != crate::skill::W098bNovaKind::Catastrophe);
                if let Some(p) = world.players.get_mut(idx as usize) {
                    if p.alive {
                        if fx_applies {
                            let hp = p.hp.to_num::<f64>();
                            // S020 灾变固定 20（`FX(ii,20)`）；S001/S021 用 `cX`(=gx)（`FX(ii,cX)`）。
                            let dmg = if kind == crate::skill::W098bNovaKind::Catastrophe {
                                20.0
                            } else {
                                gx.to_num::<f64>()
                            };
                            p.hp = if hp <= dmg + 0.5 { Fix64::from_num(0.5) } else { p.hp - Fix64::from_num(dmg) };
                            #[cfg(feature = "combat-trace")]
                            world.combat_events.push(CombatEvent::Trace { kind: "nova_self_cost", source: Some(idx), subject: p.id, hp_after: Some(p.hp) });
                        }
                        // 098c `qC`：`dX(ri,$A)` → 张力 +10（仅灾变，**无条件**，不随自伤一起跳过）。
                        if kind == crate::skill::W098bNovaKind::Catastrophe {
                            p.mana += 10.0;
                        }
                    }
                }
                let mut smite_hits: u32 = 0;
                match kind {
                    crate::skill::W098bNovaKind::Smiting => {
                        // S001 天罚（098c mC，普通局 F 键）：半径 250（按**半径**判定 `cO<=$FA`），
                        // 伤害 10+血剑，**250 内满额不衰减**；`1-d/1000` 只作用于**击退**。
                        // 依据 `mI`：伤害 `HX` 原样传 `hI`（无距离项），`lI=1-cO/$3E8` 只进击退冲量 `LI`；
                        // 对照灾变 `qC` 把伤害衰减塞进 `HX`、`lI` 传固定 1 —— 可见 `lI` 就是击退系数。
                        // 故伤害 DmgFalloff::None，击退 KbAttn::Mul(1000)。（曾误把该衰减也乘到伤害上）
                        // 098c `MC`（死亡面具）：天罚期间 `vi[ri]=2*vi`（生命偷取翻倍），结束复原。
                        // `vi` = 生命精通(mastery[0]) + 面具白送 +3（= `item_fx.lifesteal`）→ 两者同翻。
                        let scourge_double = world.players.get(idx as usize).map(|p| p.item_fx.scourge_double).unwrap_or(false);
                        if scourge_double {
                            if let Some(p) = world.players.get_mut(idx as usize) {
                                p.mastery[0] = p.mastery[0].saturating_mul(2);
                                p.item_fx.lifesteal *= 2.0;
                            }
                        }
                        smite_hits = world.explode_at(ppos, idx, radius, gx, Fix64::from_num(100.0) * gx * kb_ji, true, DeniedMode::Conditional, DmgFalloff::None, KbAttn::Mul(Fix64::from_num(1000.0)));
                        if scourge_double {
                            if let Some(p) = world.players.get_mut(idx as usize) {
                                p.mastery[0] /= 2;
                                p.item_fx.lifesteal /= 2.0;
                            }
                        }
                    }
                    crate::skill::W098bNovaKind::Catastrophe => {
                        // S020 灾变（098c `qC` 实证）：伤害按阶段 `$B/$C/$E` = **11/12/14**（+血剑 Zr）；
                        // stage0/1：半径 300、伤害 `cX - d/60`；stage2：半径 400、伤害 `cX - d/40`；
                        // 受击方为异队（`cn[] != cn[ri]`，自身/同队免疫）；放完 stage+1；自身 +50 移速 4s。
                        let stage = world.players[idx as usize].catastrophe_stage % 3;
                        let (base, r, falloff_div) = match stage {
                            0 => (11.0, 300.0, 60.0),
                            1 => (12.0, 300.0, 60.0),
                            _ => (14.0, 400.0, 40.0),
                        };
                        let stage_gx = Fix64::from_num(base) + Fix64::from_num(world.players[idx as usize].item_fx.smite_bonus);
                        let r = Fix64::from_num(r);
                        let falloff_div = Fix64::from_num(falloff_div);
                        // 098c `qC`：伤害为加法衰减，但击退 `mI(ii,gX,cX-cO/60,1)` 系数**固定 1**。
                        world.explode_at(ppos, idx, r, stage_gx, Fix64::from_num(100.0) * stage_gx * kb_ji, true, DeniedMode::Unconditional, DmgFalloff::Sub(falloff_div), KbAttn::Fixed);
                        world.players[idx as usize].catastrophe_stage = (stage + 1) % 3;
                        // （施法者自伤在下方共用 FX 块统一处理：S020 固定 20、S001/S021 用 `gx`。）
                        // 098c `qC`：`gR(ii, hR(ii)+50)` → **平加** +50 移速（非倍率）；我方 `FlatSpeed`。
                        // （098c 是 staged：+50 持续到 `pC`（6*jn 后）归还；我方简化为 4s。见台账。）
                        let p = &mut world.players[idx as usize];
                        p.add_buff(BuffKind::FlatSpeed(50.0), 4.0);
                    }
                    crate::skill::W098bNovaKind::Devotion => {
                        // S021 虔诚（098c QC，国王模式 F 技能）：伤敌同天罚（半径 250、伤害满额、击退 ×(1-d/1000)）；500 内**队友**
                        //（不含自己，JASS `gX!=ii`）回血 cX/2、+60 移速 4s。FFA 无队友 → 纯伤害 nova。
                        // 098c `QC`：伤害 `HX=cX` 不衰减，`lI=1-cO/$3E8` 只作用于击退（同 `mC`）。
                        world.explode_at(ppos, idx, radius, gx, Fix64::from_num(100.0) * gx * kb_ji, true, DeniedMode::Conditional, DmgFalloff::None, KbAttn::Mul(Fix64::from_num(1000.0)));
                        let caster_team = world.players[idx as usize].team;
                        let caster_jn = world.players[idx as usize].jn();
                        let mut healed_any = false;
                        let allies: Vec<u32> = world
                            .players
                            .iter()
                            .filter(|p| p.alive && p.id != idx && p.team == caster_team)
                            .map(|p| p.id)
                            .collect();
                        for a in allies {
                            let p = &mut world.players[a as usize];
                            if (p.pos - ppos).length_squared() <= Fix64::from_num(500.0 * 500.0) {
                                // 098c `QC`：`BX(Vv[gX], cX*0.5)`（治疗 cX/2）+ `DX(Vv[gX], cX*0.5)`（张力 −cX/2，
                                // 恒等于治疗量，非奶/2）；`250` 半径内异队 `mI` 伤害满额、击退 `1-d/1000`。
                                let heal = gx * Fix64::from_num(0.5);
                                p.hp = (p.hp + heal).min(p.max_hp);
                                p.mana = (p.mana - heal.to_num::<f64>()).max(0.0);
                                // 098c `QC`：`gR(gX, hR(gX)+60)`，归还时长 `4*jn[友]*jn[施法者]`；
                                // 我方 `FlatSpeed(+60)`（平加）；`add_buff` 内部再 ×`jn[友]`，故传入 `4*jn[施法者]`。
                                p.add_buff(BuffKind::FlatSpeed(60.0), 4.0 * caster_jn);
                                healed_any = true;
                            }
                        }
                        if healed_any {
                            world.combat_events.push(CombatEvent::HealPulse { pos: ppos, radius: Fix64::from_num(500.0) });
                        }
                    }
                }
                // 098c mC 顺序：FX 自伤在前（已上移）、DX 在后（均按命中敌数 n 结算）。
                // **`DX(ri,(Zr+1)*n)` = 张力(gn) −(Zr+1)×n（下限 0）——不是回血！**
                // （本图 JASS 大小写敏感：`DX`=−、`dX`=+；`Zr`=鲜血之剑等级 = `smite_bonus`。）
                if kind == crate::skill::W098bNovaKind::Smiting && smite_hits > 0 {
                    if let Some(p) = world.players.get_mut(idx as usize) {
                        if p.alive {
                            // 鲜血之剑拥有才生效（`Zr = smite_bonus > 0`）；减量 = `smite_recover = Zr+1`。
                            if p.item_fx.smite_bonus > 0.0 {
                                p.mana = (p.mana - p.item_fx.smite_recover * smite_hits as f64).max(0.0);
                            }
                        }
                    }
                }
                // 守护之盾（098c `HC`/`jX`）：**任一 F nova（天罚 `mC` / 灾变 `qC` / 虔诚 `QC`）施放后**，
                //   若已充能（`Ha`，火球命中时置位）→ 消耗 + 给施法者挂 `'aegs'`（`hn/=4/3` 受伤 ×0.75、
                //   `Hn/=2` 击退半减），时长 **`5*jn`**。098c 三处（`mC` 7953 / `qC` 8077 / `QC` 8165）
                //   条件完全相同：`if iV[17+24*ri] and Ha[ri]`，**与 nova 是否命中无关**（§22.2③）。
                let is_f_nova = matches!(
                    kind,
                    crate::skill::W098bNovaKind::Smiting
                        | crate::skill::W098bNovaKind::Catastrophe
                        | crate::skill::W098bNovaKind::Devotion
                );
                if is_f_nova {
                    let p = &mut world.players[idx as usize];
                    if p.aegis_charged {
                        p.aegis_charged = false;
                        let jn = p.jn();
                        p.add_buff(BuffKind::Aegis, 5.0 * jn);
                    }
                }
            }
            SkillEffect::W098bUtility { kind, speed, max_distance } => {
                // 098b 位移/增益系（M2 批次B）：duration/damage/max_distance 全走 stats（随等级），
                // speed 为常量（冲刺速度或移速乘数）。各 kind 机制见 W098bUtilKind doc。
                let dur = stats.duration.to_num::<f64>();
                match kind {
                    crate::skill::W098bUtilKind::Reflect => {
                        // 098c `gC`：激活反射盾时 `VR(ii,false)` —— 挣脱**敌方钩在自己身上**的链。
                        world.sever_links_on(idx, false);
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            p.add_buff(BuffKind::Reflect, dur);
                        }
                    }
                    crate::skill::W098bUtilKind::Rewind => {
                        // 快照 pos/HP/mana/**动量(cur_vel+control)**/**硬体(burning)**（098c `GC` 存
                        // `K/L/Q/S/U/w/Y/z/G/ev/Hr` + `Fn/gn/facing`）；3.6*jn 秒后 `RR` 回滚，
                        // 张力按 `keep=.8-.1L` 削减。
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            let keep = (0.8 - 0.1 * caster_level as f64).max(0.0);
                            p.rewind = Some(crate::player::Rewind {
                                pos: p.pos,
                                hp: p.hp,
                                mana: p.mana,
                                mana_keep: keep,
                                cur_vel: p.cur_vel,
                                kb_vel: p.kb_vel,
                                control: p.control,
                                burning: p.burning,
                                remaining: stats.duration * Fix64::from_num(p.jn()),
                            });
                        }
                    }
                    crate::skill::W098bUtilKind::Haste => {
                        // S007 急行：+35 移速（Speed buff）+ 吸收窗口（Haste buff，吸收 50%→移速）。
                        // 吸收上限 sr = 3+2×L（098c KR），每点吸收 +15 移速（Qr）。
                        // 098c `KR`：激活时 `VR(ii,false)` —— 挣脱**敌方钩在自己身上**的链。
                        world.sever_links_on(idx, false);
                        let lv = caster_level as f64;
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            // 098c `KR`：`gR(ii,hR(ii)+35)` → **平加** +35（非倍率，不随鞋子缩放）。
                            p.add_buff(BuffKind::FlatSpeed(speed.to_num::<f64>()), dur);
                            p.add_buff(BuffKind::Haste, dur);
                            p.s007_absorb = Fix64::from_num(3.0 + 2.0 * lv);
                            p.s007_bonus = Fix64::ZERO;
                        }
                    }
                    crate::skill::W098bUtilKind::Windwalk => {
                        // 疾风步·隐身（B 形态，098c IB）：隐身 + 较慢移速（无接触吸血，对齐 098c）。
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            // 098c `IB`：`gR(ii,hR(ii)+Dr/2)` → 平加 +100（非倍率）。
                            p.windwalk_state = Fix64::from_num(dur * p.jn() * p.dur_mult);
                            p.set_windwalk_buffs(speed.to_num::<f64>());
                            // 098c `IB`：进入风步 B 形态即获得一次招架就绪（`gr=true`）。
                            p.parry_ready = true;
                            p.parry_cd = Fix64::ZERO;
                        }
                    }
                    crate::skill::W098bUtilKind::Phoenix => {
                        // 冲撞·凤凰（098c WB，B4-R）：冲刺 + 凤凰态（移动指令转向+发弹）。
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            let dir = match target {
                                Some(t) => (t - p.pos).normalized(),
                                None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                            };
                            // 098c WB：固定时长 3.1*jn；初速度 20/tick ≈667/s；无距离 clamp、无直接接触伤害。
                            // 098c `bO(ii,20,TX,TY)` 是**加到现有 Q/S**，不是覆盖。
                            p.cur_vel += dir * speed;
                            p.phoenix_remaining = stats.duration * Fix64::from_num(p.jn());
                        }
                    }
                    crate::skill::W098bUtilKind::Charge => {
                        // 疾风步·冲锋（098c RB，B4）：移速 buff + 接触踢击窗口（撞敌冲锋伤害 `4.6+.8L` = `5.4+0.8(L-1)`，098c `CA`）。
                        // 098c RB 两形态都挂 'Agho' 隐身（war3map_pretty.j:5781-5804），A 形态（冲锋）同样隐身。
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            // 098c `RB`：`gR(ii,hR(ii)+Dr)`，`Dr=$C8=200` → 平加 +200（非倍率）。
                            p.windwalk_state = Fix64::from_num(dur * p.jn() * p.dur_mult);
                            p.set_windwalk_buffs(speed.to_num::<f64>());
                            // 098c `RB`：进入冲锋 A 形态（`fr=true`）。
                            p.charging = true;
                            p.kick = Some(Kick {
                                push_power: Fix64::from_num(150.0),
                                push_time: Fix64::from_num(0.3),
                                push_damage: stats.damage,
                                remaining: p.windwalk_state,
                                kind: KickKind::WindwalkCharge,
                            });
                        }
                    }
                    crate::skill::W098bUtilKind::Blink => {
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            if let Some(t) = target {
                                let d = t - p.pos;
                                let dist = d.length();
                                let md = (stats.max_distance.max(max_distance)) * Fix64::from_num(ei_mult(false));
                                if dist > md {
                                    p.pos += d.normalized() * md;
                                } else {
                                    p.pos = t;
                                }
                            }
                        }
                    }
                    crate::skill::W098bUtilKind::Dash => {
                        // 冲撞（098b IB / 098c 对齐）：1300/s 强制位移 + 冲刺期间踢击窗口（撞人 KI 伤+击退）。
                        // 时长 = min(点击距离, 最大距离)/速度。
                        // 注意：098c `ev` 另有手调的 +3 tick 尾部（补偿最后一 tick 的 20% 速度/残影），
                        // 本实现按用户拍板选 B：为了使冲撞停在点击点附近，**有意去掉该 +3 tick**。
                        // 撞敌即停见碰撞结算，撞墙截断见 resolve_obstacles（清 control）。
                        if let Some(p) = world.players.get_mut(idx as usize) {
                            let dir = match target {
                                Some(t) => { let d = t - p.pos; if d.length() > Fix64::ZERO { d.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) } }
                                None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                            };
                            let max_d = stats.max_distance * Fix64::from_num(ei_mult(false));
                            let dist = match target {
                                Some(t) => (t - p.pos).length().min(max_d),
                                None => max_d,
                            };
                            let dur_s = (dist / speed).to_num::<f64>();
                            p.push(dir * speed, dur_s);
                            // 098c `AB`：把击退速度 `U/w` 替换为沿冲刺方向的 `hr=Gr*(1-.96)`（≈52/s），不是相加。
                            // 098c `AB` 把旧击退替换为 `U/w=52/s`；但 098c 的 Q/S 每 tick 会乘 .96，
                            // 52 正好抵消该衰减（39*.96+1.56=39）。我们的 control 是恒定速度、不衰减，
                            // 因此这里只清掉旧击退，不再额外加 52（否则冲刺速度会变成 1352/s）。
                            p.kb_vel = Vec2::ZERO;
                            p.kick = Some(Kick {
                                push_power: Fix64::from_num(100.0) * stats.damage, // 基数 100（目标 mana 放大 TODO）
                                push_time: Fix64::from_num(W098B_KB_TIME),
                                push_damage: stats.damage,
                                remaining: Fix64::from_num(dur_s),
                                kind: KickKind::BurningDash, // 098c BA：命中即停（Q=S=U=w=0）
                            });
                            // 098c `Hr`：S012 A 冲刺期间处于燃烧状态（撞队友 → Burnout）。
                            p.burning = true;
                        }
                    }
                    crate::skill::W098bUtilKind::Swap => {
                        // 移形换位（098b mB）：目标点附近有敌则互换位置，否则自身瞬移过去
                        //（复用 TestSwap 的目标搜索语义；弹体化 TODO）。
                        if let Some(t) = target {
                            let ppos = world.players[idx as usize].pos;
                            let d = t - ppos;
                            let dist = d.length();
                            let md = stats.max_distance.max(max_distance);
                            let real_dist = if dist > md { md } else { dist };
                            let near_r = Fix64::from_num(0.51 * 60.0);
                            if real_dist > near_r {
                                let dir = if dist > Fix64::ZERO { d.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) };
                                let realplace = ppos + dir * real_dist;
                                let enemy_pos = world.nearest_other_enemy(realplace, idx);
                                let eid = enemy_pos.and_then(|epos| {
                                    let d2 = epos - realplace;
                                    if d2.length_squared() <= near_r * near_r {
                                        world.players.iter().find(|q| q.alive && q.id != idx && (q.pos - epos).length_squared() < Fix64::from_num(1.0)).map(|q| q.id)
                                    } else { None }
                                });
                                if let Some(eid) = eid {
                                    let epos = world.players[eid as usize].pos;
                                    world.players[eid as usize].pos = ppos;
                                    world.players[idx as usize].pos = epos;
                                } else {
                                    world.players[idx as usize].pos = realplace;
                                }
                            }
                        }
                    }
                }
            }
            SkillEffect::W098bBolt { range, kb_ji } => {
                // 098c 闪电（jb/Bb）：普通中立柱截停光束，敌方盾面反射光束。
                enum BoltHit {
                    Player(u32),
                    Shield(u32),
                    Pillar,
                    Projectile(usize),
                }

                let gx = stats.damage;
                let caster = &world.players[idx as usize];
                // 起点前移仅用于出光位置，近点也沿施法者中心确定的方向。
                let mut dir = towards(caster.pos, target);
                let mut origin = caster.pos + dir * caster.radius;
                let mut ray_owner = idx;
                let xi_aoe = caster.mastery[1] as f64;
                // 时间精通：闪电射程 +15%/级（JASS jb 600×(1+.15ei)）。
                let mut remaining = range * Fix64::from_num(ei_mult(true));
                // 两面近乎相贴的敌盾可能来回反射，沿用四段上限约束每次施法。
                for _ in 0..4 {
                    let caster_team = world.players[ray_owner as usize].team;
                    let mut best_t = remaining;
                    let mut hit = None;
                    for q in &world.players {
                        if !q.alive || q.id == ray_owner || q.team == caster_team {
                            continue;
                        }
                        let (radius, candidate) = if q.shield() {
                            let offset = q.pos - origin;
                            let forward = offset.dot(dir);
                            let shield_radius = q.radius;
                            // 原版盾面只接收从前方相交的光束，恰好相切时不反射。
                            if forward <= Fix64::ZERO
                                || offset.length_squared() - forward * forward >= shield_radius * shield_radius
                            {
                                continue;
                            }
                            (shield_radius, BoltHit::Shield(q.id))
                        } else {
                            (q.radius, BoltHit::Player(q.id))
                        };
                        if let Some((t, _)) = World::ray_circle_t(origin, dir, q.pos, radius) {
                            if t < best_t {
                                best_t = t;
                                hit = Some(candidate);
                            }
                        }
                    }
                    for o in &world.obstacles {
                        if let Some((t, _)) = World::ray_circle_t(origin, dir, o.pos, o.radius) {
                            if t < best_t {
                                best_t = t;
                                hit = Some(BoltHit::Pillar);
                            }
                        }
                    }
                    // 098c Bb: the allied exception is Vi = ib (ordinary fireball).
                    for (pi, pr) in world.projectiles.iter().enumerate() {
                        if !pr.alive {
                            continue;
                        }
                        let ProjectileKind::W098b { radius, is_fireball, ignite, col_mask, .. } = &pr.kind else {
                            continue;
                        };
                        if *col_mask & W098B_COL_MISSILE == 0 {
                            continue;
                        }
                        let enemy = world.players.get(pr.owner as usize).map(|p| p.team) != Some(caster_team);
                        let ordinary_fireball = *is_fireball && ignite.is_none();
                        if !enemy && !ordinary_fireball {
                            continue;
                        }
                        if let Some((t, _)) = World::ray_circle_t(origin, dir, pr.pos, *radius) {
                            if t < best_t {
                                best_t = t;
                                hit = Some(BoltHit::Projectile(pi));
                            }
                        }
                    }
                    if matches!(hit, Some(BoltHit::Shield(_))) && best_t == Fix64::ZERO {
                        break; // 出光点已在敌盾内，不再抛出反射射线。
                    }
                    let seg_end = origin + dir * best_t;
                    world.lightning_visual.push((origin, seg_end, Fix64::from_num(0.1)));
                    // 命中时在接触点做范围精通溅射；直击术士不吃同点 AoE（098c `sI`）。
                    let aoe_at_hit = |w: &mut World, victim: Option<u32>| {
                        if xi_aoe > 0.0 {
                            let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi_aoe));
                            let qi = 0.15 * xi_aoe;
                            if w.lightning_splash_damage(seg_end, ray_owner, gx, radius, qi, victim) > 0 {
                                w.combat_events.push(CombatEvent::Splash { pos: seg_end, radius });
                            }
                        }
                    };
                    match hit {
                        Some(BoltHit::Shield(owner)) => {
                            remaining -= best_t;
                            if remaining <= Fix64::from_num(100) {
                                break;
                            }
                            let normal = seg_end - world.players[owner as usize].pos;
                            dir = crate::fix::bounce_off(dir, normal, Fix64::ONE);
                            origin = seg_end;
                            ray_owner = owner;
                            continue;
                        }
                        Some(BoltHit::Player(pid)) => {
                            let vmana = world.players[pid as usize].mana;
                            let vic_hn = world.players[pid as usize].dmg_taken_mult;
                            let atk_gn = world.players[ray_owner as usize].gn_factor();
                            world.damage_player(pid, gx, Some(ray_owner));
                            if let Some(p) = world.players.get_mut(pid as usize) {
                                if p.alive {
                                    let kb = warlock_ki_knockback(vmana, gx, kb_ji, atk_gn, vic_hn);
                                    p.push_knockback(dir * kb * world.knockback_mult);
                                }
                            }
                            aoe_at_hit(world, Some(pid));
                        }
                        Some(BoltHit::Projectile(pi)) => {
                            let owner = world.projectiles[pi].owner;
                            let ppos = world.projectiles[pi].pos;
                            let (blast, blast_dmg, kb_ji_p, blast_floor) = match &world.projectiles[pi].kind {
                                ProjectileKind::W098b { blast, blast_dmg, kb_ji, blast_floor, .. } => {
                                    (*blast, *blast_dmg, *kb_ji, *blast_floor)
                                }
                                _ => unreachable!(),
                            };
                            let same_team = world.players.get(owner as usize).map(|p| p.team) == Some(caster_team);
                            if same_team {
                                // Only ordinary fireballs pass the allied ray filter. Bb reads ur[Vv[db]].
                                let level = world.players[owner as usize].skill_level(SkillId::S000);
                                let fbdmg = DefTable::def_for(SkillId::S000, false).stats_at(level).damage;
                                world.detonate_lightning_fireball(ppos, owner, fbdmg, gx);
                                world.projectiles[pi].alive = false;
                            } else if world.projectiles[pi].kind.is_twin() {
                                // 098c Bb calls Jv on a missile; CC sets collision and expiry
                                // callbacks for twins, leaving Jv unset.
                                aoe_at_hit(world, None);
                            } else {
                                // 098c：触发该弹体的 `Jv`（销毁回调）；我们销毁并按 `blast` 触发爆炸。
                                world.projectiles[pi].alive = false;
                                if let Some(r) = blast {
                                    world.explode_at(ppos, owner, r, blast_dmg, Fix64::from_num(100.0) * blast_dmg * kb_ji_p, false, DeniedMode::Off, DmgFalloff::FloorMul(blast_floor), KbAttn::Fixed);
                                }
                                aoe_at_hit(world, None);
                            }
                        }
                        Some(BoltHit::Pillar) => aoe_at_hit(world, None),
                        None => {} // 无命中时光束到射程终点，不触发范围精通。
                    }
                    break;
                }
            }
            SkillEffect::Missile { .. } => {
                // 追踪导弹：锁定点击处最近的敌人全速直追；命中爆炸伤+击退。（数值走 stats，随等级成长）
                let ppos = world.players[idx as usize].pos;
                // 找出点击出发点（target 或施法者位置）最近的非施法者敌人
                let anchor = target.unwrap_or(ppos);
                let aim = world.nearest_other_enemy(anchor, idx);
                let dir = match aim {
                    Some(epos) => {
                        let d = epos - ppos;
                        if d.length() > Fix64::ZERO {
                            d.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        }
                    }
                    None => {
                        let d = anchor - ppos;
                        if d.length() > Fix64::ZERO {
                            d.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        }
                    }
                };
                world.projectiles.push(Projectile {
                    owner: idx,
                    kind: ProjectileKind::Missile {
                        dir,
                        speed: stats.speed,
                        damage: stats.damage,
                        radius: stats.radius,
                        push_power: stats.push_power,
                        push_time: stats.push_time,
                        remaining: stats.range,
                    },
                    pos: ppos,
                    alive: true,
                });
            }
            SkillEffect::Boomerang { accelerate, .. } => {
                // 回旋镖（D2）：朝目标方向飞出，随后持续向施法者加速回飞；撞障碍反弹；命中爆炸伤+击退。
                // 数值走 stats（随等级成长）；accelerate 无成长字段，用 effect 固定值。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Boomerang {
                            vel: dir * stats.speed,
                            accelerate,
                            damage: stats.damage,
                            radius: stats.radius,
                            push_power: stats.push_power,
                            push_time: stats.push_time,
                            life: stats.duration,
                            owner_pos: p.pos,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Banana { count, turn_rad, .. } => {
                // 双香蕉曲线弹（D4）：朝施法方向两侧各打一发曲线弹，命中爆炸伤+击退。
                // 数值走 stats（随等级成长）；turn_rad 无成长字段，用 effect 固定值。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let base_dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    let span = (count as f64 - 1.0) / 2.0; // 居中分布
                    for i in 0..count {
                        // 原版 D4：两发呈 ±45° 对称曲线（BananaScript setmm 相反符号）
                        let off = (i as f64 - span) * 0.5; // count=2 → -0.25 / +0.25
                        let start_dir = crate::fix::rotate_ccw(base_dir, Fix64::from_num(off));
                        world.projectiles.push(Projectile {
                            owner: idx,
                            kind: ProjectileKind::Banana {
                                dir: start_dir,
                                speed: stats.speed,
                                turn: Fix64::from_num(turn_rad * if off < 0.0 { 1.0 } else { -1.0 }),
                                damage: stats.damage,
                                radius: stats.radius,
                                push_power: stats.push_power,
                                push_time: stats.push_time,
                                life: stats.duration,
                            },
                            pos: p.pos,
                            alive: true,
                        });
                    }
                }
            }
            SkillEffect::RollProjectile { .. } => {
                // 滚动火球（E1b）：沿方向直线滚动，接触范围内持续掉血。（数值走 stats，随等级成长）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Rolling {
                            dir,
                            speed: stats.speed,
                            damage_per_sec: stats.damage,
                            radius: stats.radius,
                            remaining: stats.range,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::ScatterBurst { count, step_rad, .. } => {
                // 撒弹线（E3）：到终点爆散一个扇形。（数值走 stats，随等级成长）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::ScatterLine {
                            dir,
                            speed: stats.speed,
                            remaining: stats.range,
                            scatter: ScatterKind::Burst {
                                count,
                                step_rad: Fix64::from_num(step_rad),
                                bullet_speed: stats.speed,
                            },
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::ScatterPeriodic { count, interval, turn_rad, .. } => {
                // 撒弹线（E3b）：飞行途中周期性散射击并旋转。（数值走 stats，随等级成长）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::ScatterLine {
                            dir,
                            speed: stats.speed,
                            remaining: stats.range,
                            scatter: ScatterKind::Periodic {
                                count,
                                interval: Fix64::from_num(interval),
                                elapsed: Fix64::ZERO,
                                bullet_speed: stats.speed,
                                turn_rad: Fix64::from_num(turn_rad),
                            },
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Blink { .. } => {
                // 朝目标方向瞬移至多 `stats.max_distance`
                if let Some(p) = world.players.get_mut(idx as usize) {
                    if let Some(t) = target {
                        let d = t - p.pos;
                        let dist = d.length();
                        let md = stats.max_distance;
                        if dist > md {
                            p.pos += d.normalized() * md;
                        } else {
                            p.pos = t;
                        }
                    }
                }
            }
            SkillEffect::Blink2 { .. } => {
                // 二段闪·第一段：同普通闪烁，随后开启一段可免冷却再闪一次的窗口。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    if let Some(t) = target {
                        let d = t - p.pos;
                        let dist = d.length();
                        let md = stats.max_distance;
                        if dist > md {
                            p.pos += d.normalized() * md;
                        } else {
                            p.pos = t;
                        }
                    }
                    p.blink2_window = Some(stats.duration); // duration = 二段可用窗口
                }
            }
            SkillEffect::DashSlash { .. } => {
                // 冲刺斩：进入无限时长 + 全程隐身直线冲刺，直到玩家给新移动命令（IdoDSWL）。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => {
                            let d = t - p.pos;
                            if d.length() > Fix64::ZERO {
                                d.normalized()
                            } else {
                                Vec2::new(Fix64::ONE, Fix64::ZERO)
                            }
                        }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    p.dash_active = true;
                    p.dash_vel = dir * stats.speed.max(Fix64::ONE);
                    p.add_buff(BuffKind::Stealth, 3600.0); // 长期隐身，直到 IdoDSWL 移除
                }
            }
            SkillEffect::BlinkToWall { .. } => {
                // 闪到墙：先以不可变借读取起点/方向/命中，再落点，避免与修改 pos 冲突。
                let (ppos, pradius) = {
                    let p = &world.players[idx as usize];
                    (p.pos, p.radius)
                };
                let dir = match target {
                    Some(t) => {
                        let d = t - ppos;
                        if d.length() > Fix64::ZERO {
                            d.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        }
                    }
                    None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                };
                let origin = ppos + dir * pradius;
                let maxd = stats.max_distance;
                let land = match world.raycast_first(origin, dir, maxd, idx) {
                    Some(hit) => hit - dir * pradius, // 落在命中点前空一格
                    None => ppos + dir * maxd,
                };
                if let Some(p) = world.players.get_mut(idx as usize) {
                    p.pos = land;
                }
            }
            SkillEffect::Rock { .. } => {
                // 生成一个延时爆炸的石头
                if let Some(t) = target {
                    let pr = Projectile {
                        owner: idx,
                        kind: ProjectileKind::Rock {
                            fuse: stats.duration,
                            radius: stats.radius,
                            damage: stats.damage,
                            bomb_force: Fix64::from_num(8.0),
                        },
                        pos: t,
                        alive: true,
                    };
                    world.projectiles.push(pr);
                }
            }
            SkillEffect::DashStrike { .. } => {
                // 冲锋：朝目标方向高速移动 + 撞击踢击，持续一段时间
                // （改用自己的强制位移模型 push，与击退共享一套计时）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = match target {
                        Some(t) => { let d = t - p.pos; if d.length() > Fix64::ZERO { d.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) } }
                        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
                    };
                    p.push(dir * stats.speed.max(Fix64::ONE), stats.duration.to_num::<f64>());
                    // 098c `AB`：同时把击退速度 `U/w` **替换**为沿冲刺方向的 `hr = Gr*(1-.96)`（≈52/s）。
                    // 不是相加；否则被击退时冲撞会飞得比正常冲刺更远。
                    // 098c 的 U/w 是抵消 Q/S 的 .96 每 tick 衰减；我们的 control 不衰减，故只清旧击退。
                    p.kb_vel = Vec2::ZERO;
                    p.kick = Some(Kick {
                        push_power: stats.push_power,
                        push_time: stats.push_time,
                        push_damage: stats.push_damage,
                        remaining: stats.duration,
                        kind: KickKind::Contact,
                    });
                }
            }
            SkillEffect::StealthPush { duration, .. } => {
                // 潜行踢：隐身 + 接触踢击，持续一段时间（时长来自技能效果定义，非 growth）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    p.add_buff(BuffKind::Stealth, duration.to_num::<f64>());
                    p.kick = Some(Kick {
                        push_power: stats.push_power,
                        push_time: stats.push_time,
                        push_damage: stats.push_damage,
                        remaining: duration,
                        kind: KickKind::Contact,
                    });
                }
            }
            SkillEffect::StealthPush2 { duration, .. } => {
                // 潜行踢·连推（E2b）：撞障碍后 0.3s 重新触发踢击（总窗口内可反复）。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let k = Kick {
                        push_power: stats.push_power,
                        push_time: stats.push_time,
                        push_damage: stats.push_damage,
                        remaining: duration,
                        kind: KickKind::Contact,
                    };
                    p.add_buff(BuffKind::Stealth, duration.to_num::<f64>());
                    p.kick = Some(k);
                    p.ricochet_kick = Some(k);
                    p.ricochet_window = duration;
                    p.ricochet_pending = None;
                }
            }
            SkillEffect::Shadow => {
                // 影身（C3）：若已有锚点则传送回锚点并清记号；否则在当前位置放下锚点并起一个有效期窗口。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    match p.shadow_anchor {
                        Some(anchor) => {
                            p.pos = anchor;
                            p.shadow_anchor = None;
                            p.shadow_window = Fix64::ZERO;
                        }
                        None => {
                            p.shadow_anchor = Some(p.pos);
                            p.shadow_window = stats.duration; // maxshadowtime
                        }
                    }
                }
            }
            SkillEffect::FakeSetup { max_time } => {
                // C4 幻象·第一阶段：进入「待幻」，等待右键设移动目标时触发留假身+瞬移。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    p.fake_active = Some(max_time); // 存的是剩余最长等待时间
                    p.move_target = None; // 施法会取消当前移动命令
                }
            }
            SkillEffect::ChainLeech { heal, .. } => {
                // T1b 吸血链镖：命中吸血 + 链下一个。（speed/damage 走 stats，随等级成长）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Chain {
                            dir,
                            speed: stats.speed,
                            damage: stats.damage,
                            heal,
                            ratio: Fix64::ONE,
                            ratio_decay: Fix64::ZERO,
                            life: Fix64::from_num(1.5),
                            last_target: u32::MAX,
                            owner: idx,
                            max_chain: 3,
                            hit_count: 0,
                            turn_delay: Fix64::ZERO,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::TurnLeech { heal, turn_delay, .. } => {
                // TestLeech 转镖吸血：先直线飞 turn_delay 再转向最近敌人，命中吸血 + 链
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Chain {
                            dir,
                            speed: stats.speed,
                            damage: stats.damage,
                            heal,
                            ratio: Fix64::ONE,
                            ratio_decay: Fix64::ZERO,
                            life: Fix64::from_num(1.5),
                            last_target: u32::MAX,
                            owner: idx,
                            max_chain: 3,
                            hit_count: 0,
                            turn_delay,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::JumpDecay { ratio_decay, .. } => {
                // T3 跳弹·衰减：命中后跳到下一个，伤害逐跳衰减。（speed/damage 走 stats，随等级成长）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Chain {
                            dir,
                            speed: stats.speed,
                            damage: stats.damage,
                            heal: Fix64::ZERO,
                            ratio: Fix64::ONE,
                            ratio_decay,
                            life: Fix64::from_num(1.5),
                            last_target: u32::MAX,
                            owner: idx,
                            max_chain: 8,
                            hit_count: 0,
                            turn_delay: Fix64::ZERO,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Volley { count, spread_step, .. } => {
                // T2b 扇面齐射：从 -count/2 到 +count/2 一次喷出。（bullet_speed/damage 走 stats）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let base = towards(p.pos, target);
                    let span = (count as f64 - 1.0) / 2.0 * spread_step;
                    for i in 0..count {
                        let off = (i as f64) * spread_step - span;
                        let d = crate::fix::rotate_ccw(base, Fix64::from_num(off));
                        world.projectiles.push(Projectile {
                            owner: idx,
                            kind: ProjectileKind::Bullet {
                                dir: d,
                                speed: stats.speed,
                                damage: stats.damage,
                                radius: Fix64::from_num(0.5),
                                remaining: Fix64::from_num(SABULLET_RANGE),
                            },
                            pos: p.pos,
                            alive: true,
                        });
                    }
                }
            }
            SkillEffect::Sweep { count, cadence, turn_step, .. } => {
                // T2 扇扫连射：设发射器状态，由世界逐帧依次发射。（bullet_speed/damage 走 stats）
                // 连发数：098c 为**随等级成长**（S015 流射 6→12），由 growth.extra_* 经 `stats.extra` 传入；
                // 未配置（=0）时回退到效果里的静态 `count`，保持既有技能行为不变。
                let n = if stats.extra > Fix64::ZERO {
                    (stats.extra.to_num::<f64>().round() as u32).max(1)
                } else {
                    count
                };
                // 每发射程：098c `Xc` = 速度(1200) × 寿命(`(1+.1ei)/1.2`) = `1000·(1+.1ei)`；
                // 未配置 `max_distance` 的旧技能（T2Shot）回退到 `SABULLET_RANGE`。
                let range = if stats.max_distance > Fix64::ZERO {
                    stats.max_distance * Fix64::from_num(ei_mult(false))
                } else {
                    Fix64::from_num(SABULLET_RANGE)
                };
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let base = towards(p.pos, target);
                    p.sweep = Some(crate::player::SweepState {
                        dir: base,
                        bullet_speed: stats.speed,
                        damage: stats.damage,
                        range,
                        remaining: n,
                        cadence,
                        turn_step,
                        elapsed: 0.0,
                        id: idx,
                    });
                }
            }
            SkillEffect::BonusChain { .. } => {
                // T3b 蓄力跳弹：发射一枚直线炸弹（伤害含累计 damageplus）。（数值走 stats）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dmg = stats.damage + Fix64::from_num(p.damageplus);
                    let dir = towards(p.pos, target);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::BonusBomb {
                            dir,
                            speed: stats.speed,
                            damage: dmg,
                            radius: Fix64::from_num(0.8),
                            push_power: Fix64::from_num(6.0),
                            push_time: Fix64::from_num(1.0),
                            remaining: stats.range,
                            owner: idx,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Tether { beam, .. } => {
                // 回拉线（Y1/Y1b）：锁定点击处最近目标，拉向施法者并持续掉血。（数值走 stats）
                let ppos = world.players[idx as usize].pos;
                let anchor = target.unwrap_or(ppos);
                let tgt = world.nearest_other_enemy(anchor, idx);
                if let Some(tpos) = tgt {
                    let tid = world
                        .players
                        .iter()
                        .find(|p| p.alive && p.id != idx && (p.pos - tpos).length_squared() < Fix64::from_num(0.01))
                        .map(|p| p.id)
                        .unwrap_or(u32::MAX);
                    if tid != u32::MAX {
                        world.projectiles.push(Projectile {
                            owner: idx,
                            kind: ProjectileKind::Tether {
                                owner: idx,
                                anchor: TetherAnchor::Player(tid),
                                damage_per_sec: stats.damage,
                                beam_dps: Fix64::ZERO,
                                pull: TetherPull::TargetToOwner,
                                remaining: Some(stats.duration),
                                beam,
                                red: false,
                            },
                            pos: ppos,
                            alive: true,
                        });
                    }
                }
            }
            SkillEffect::PushShot { .. } => {
                // 撞击迟缓（Y2）/直弹：直线弹命中→伤害 + 强推 push_time。（数值走 stats）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::PushBullet {
                            dir,
                            speed: stats.speed,
                            damage: stats.damage,
                            radius: Fix64::from_num(0.6),
                            push_power: stats.push_power,
                            push_time: stats.push_time,
                            remaining: stats.range,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::Lightning => {
                // 雷电（D1）：指向性即时射线，命中敌人伤害+推，撞障碍则停在障碍前（无效果）。
                let (ppos, pradius) = {
                    let p = &world.players[idx as usize];
                    (p.pos, p.radius)
                };
                let dir = towards(ppos, target);
                let origin = ppos + dir * pradius;
                let maxd = stats.range;
                // 本帧闪电的终点：命中点（玩家/障碍）或射线最大距离处；供 client 画闪电线（Unity 原版 Drawline）。
                let end = if let Some(hit) = world.raycast_first(origin, dir, maxd, idx) {
                    // 命中点若落在某存活玩家表面 → 命中该玩家（伤害 + 沿射线方向推）。
                    let mut hit_player: Option<u32> = None;
                    for p in world.players.iter() {
                        if !p.alive || p.id == idx {
                            continue;
                        }
                        if (p.pos - hit).length_squared() <= p.radius * p.radius {
                            hit_player = Some(p.id);
                            break;
                        }
                    }
                    if let Some(pid) = hit_player {
                        world.damage_player(pid, stats.damage, Some(idx));
                        if let Some(p) = world.players.get_mut(pid as usize) {
                            if p.alive {
                                p.push(dir * stats.push_power, stats.push_time.to_num::<f64>());
                            }
                        }
                    }
                    // 命中障碍：雷电被阻挡，无额外效果。
                    hit
                } else {
                    origin + dir * maxd
                };
                world.lightning_visual.push((origin, end, Fix64::from_num(0.1)));
            }
            SkillEffect::Swap { .. } => {
                // 换位（R3a）：点目标，若目标位置附近有敌人则与之互换位置，否则自身瞬移过去。
                if let Some(t) = target {
                    let ppos = world.players[idx as usize].pos;
                    let d = t - ppos;
                    let dist = d.length();
                    let md = stats.max_distance;
                    let real_dist = if dist > md { md } else { dist };
                    // 过近不施法（旧尺度 0.51 → war3 尺度 ×60 ≈ 两个英雄半径；过渡换算见 PORT_098B_DECISIONS.md D4）。
                    if real_dist > Fix64::from_num(0.51 * 60.0) {
                        let dir = if dist > Fix64::ZERO {
                            d.normalized()
                        } else {
                            Vec2::new(Fix64::ONE, Fix64::ZERO)
                        };
                        let realplace = ppos + dir * real_dist;
                        // 目标位置附近是否有敌人（足够近视为"点到敌人"；判定半径同上 ×60）。
                        let enemy_pos = world.nearest_other_enemy(realplace, idx);
                        let near_r = Fix64::from_num(0.51 * 60.0);
                        let eid = enemy_pos.and_then(|epos| {
                            let d2 = epos - realplace;
                            if d2.length_squared() <= near_r * near_r {
                                world
                                    .players
                                    .iter()
                                    .find(|p| p.alive && p.id != idx && (p.pos - epos).length_squared() < Fix64::from_num(1.0))
                                    .map(|p| p.id)
                            } else {
                                None
                            }
                        });
                        if let Some(eid) = eid {
                            let epos = world.players[eid as usize].pos;
                            world.players[eid as usize].pos = ppos;
                            world.players[idx as usize].pos = epos;
                        } else {
                            world.players[idx as usize].pos = realplace;
                        }
                    }
                }
            }
            SkillEffect::BindLine { count, bind_time, .. } => {
                // 束缚线（Y2b）：制造一段朝目标推进、收拢后束缚线上敌人的线。（speed 走 stats）
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    // 线长（旧尺度 6 → war3 尺度 ×60，过渡换算见 PORT_098B_DECISIONS.md D4）
                    let end = p.pos + dir * Fix64::from_num(6.0 * 60.0);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::BindLine {
                            dir,
                            speed: stats.speed,
                            count,
                            fired: 0,
                            bind_time: Fix64::from_num(bind_time),
                            from: p.pos,
                            end,
                        },
                        pos: p.pos,
                        alive: true,
                    });
                }
            }
            SkillEffect::GravityZone { pull_speed, .. } => {
                // 引力·暗物质（S018A，098c `Jc`）：从**施法者**处发射弹体，以 400/s 飞向目标点；
                // 飞行途中每 tick 拉拽（半径 600）并伤害（半径 274）附近敌人（见 step_projectiles/step_area_forces）。
                // 吸引力（098c Force）随等级成长，走 stats.extra；effect 的 pull_speed 仅作 L1 兜底。
                // 098c `Hc` 是“每 tick 位移”（故意不乘 `.03`，而速度类都写 `速度×.03`），
                // 故速度 = `Hc/0.03`；tooltip `Force = Hc×20` → 实际速度 = `Force×5/3`。
                // 交叉验证：锁链拉拽为 `1.4/tick`（已知温和）；若按“每 tick 叠加+阻尼”解释会达 ~1120/s（荒谬），
                // 因此应为“每 tick 位移直读”模型。
                let force = if stats.extra > Fix64::ZERO { stats.extra } else { pull_speed };
                let pull = force * Fix64::from_num(5.0 / 3.0);
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dir = towards(p.pos, target);
                    let from = p.pos;
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Gravity {
                            dir,
                            speed: stats.speed,
                            radius: stats.radius,
                            pull_speed: pull,
                            damage_per_sec: stats.damage,
                            remaining: stats.duration,
                        },
                        pos: from,
                        alive: true,
                    });
                }
            }
            SkillEffect::StarZone { heal_per_sec, .. } => {
                // 星域/力场（Y3b/B4-Y）：点击处放持续伤敌的星。
                // 力场（S018B 形态）heal 走 stats.extra，且 heal_team=治疗范围内全部队友。
                let alt = world.players.get(idx as usize).map(|q| q.form_of(id)).unwrap_or(false);
                let place = target.unwrap_or(world.players[idx as usize].pos);
                let heal = if heal_per_sec > Fix64::ZERO { heal_per_sec } else { stats.extra };
                // 半径随**范围精通**缩放（098c `Lc`：`Rv=250×.7√(1+.1·xi)`＝175√(1+.1·xi)，
                // xi = 端口 `mastery[1]`（字段名 `range`，实为 Area of Effect）。
                let area_mastery = world.players.get(idx as usize).map(|q| q.mastery[1] as f64).unwrap_or(0.0);
                let radius = Fix64::from_num(stats.radius.to_num::<f64>() * (1.0 + 0.1 * area_mastery).sqrt());
                if id == crate::skill::SkillId::S018 && alt {
                    // S018B 力场弹（098c `Mc`）：850/s 飞行弹到落点（射程上限 `850×(1+.1ei)`、`Av` 全 false
                    // → 不参与碰撞），到点由 `Lc` 在**弹体位置**生成力场（`Gv=ca`）。力场参数随弹体携带：
                    // `radius`=力场半径、`gx`=DPS、`ignite`=每秒治疗、`debuff_dur`=持续。
                    let ppos = world.players[idx as usize].pos;
                    let d = place - ppos;
                    let dist = d.length();
                    let dir = if dist > Fix64::ZERO {
                        d.normalized()
                    } else {
                        Vec2::new(Fix64::ONE, Fix64::ZERO)
                    };
                    let ei = world.players[idx as usize].mastery[2] as f64;
                    let cap = Fix64::from_num(850.0 * (1.0 + 0.1 * ei));
                    let travel = dist.min(cap);
                    let life = travel / Fix64::from_num(850.0);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::W098b {
                            proj: crate::skill::W098bProjKind::Straight,
                            vel: dir * Fix64::from_num(850.0),
                            speed: Fix64::from_num(850.0),
                            radius,
                            remaining: life,
                            life,
                            gx: stats.damage,
                            pillar_dmg: Fix64::ZERO,
                            kb_ji: Fix64::ZERO,
                            ignite: Some(heal),
                            blast: None,
                            target: None,
                            bob_phase: BoomerangPhase::Out,
                            on_hit: crate::skill::W098bOnHit::StarField,
                            debuff_dur: stats.duration,
                            lateral: Fix64::ZERO,
                            forward_dir: dir,
                            out_dist: travel,
                            burst: 0,
                            emit_cooldown: Fix64::ZERO,
                            emit_angle: 0.0,
                            pillar_bounce: false,
                            pillar_rest: Fix64::ZERO,
                            lightning_dmg: Fix64::ZERO,
                            weaken_armed: false,
                            blast_dmg: Fix64::ZERO,
                            blast_floor: Fix64::ZERO,
                            blast_on_expiry: false,
                            is_fireball: false,
                            class: ProjClass::NoReflect,
                            direct_dmg: None,
                            chase: None,
                            col_mask: 0,
                            s009_role: S009_ROLE_NONE,
                        },
                        pos: ppos,
                        alive: true,
                    });
                } else {
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Star {
                            owner: idx,
                            radius,
                            damage_per_sec: stats.damage,
                            heal_per_sec: heal,
                            remaining: stats.duration,
                            heal_team: id == crate::skill::SkillId::S018 && alt,
                        },
                        pos: place,
                        alive: true,
                    });
                }
            }
            SkillEffect::LineBeam { .. } => {
                // 旧的持续线占位已由 ScatterBurst 取代；此处不再落地。
            }
            SkillEffect::Mirror { count, duration, speed_bonus, fire_interval, clone_offset } => {
                // 镜像分身（C 栏）：施法者获得 +speed_bonus 移速倍率、持续 duration，
                // 期间免疫锁链与减益（「否决锁链和负面效果」）；并生成 count 个跟随施法者、
                // 周期施放火球的分身。火球伤害走 growth.damage（文档 1/1.5/2/2.5/3/3.5）。
                if let Some(p) = world.players.get_mut(idx as usize) {
                    let dur = duration.to_num::<f64>().max(0.01);
                    p.add_buff(BuffKind::Speed(1.0 + speed_bonus.to_num::<f64>()), dur);
                    p.add_buff(BuffKind::Mirror, dur);
                }
                let ppos = world.players[idx as usize].pos;
                let base = clone_offset;
                let fb_dmg = stats.damage;
                let n = count.max(1);
                for k in 0..n {
                    // 沿 X 轴左右交错分布（偶数时对称、奇数时居中也占一个）。
                    let sign = if n == 1 {
                        Fix64::ZERO
                    } else if k % 2 == 0 {
                        Fix64::ONE
                    } else {
                        -Fix64::ONE
                    };
                    let off = Vec2::new(base * sign, Fix64::ZERO);
                    world.projectiles.push(Projectile {
                        owner: idx,
                        kind: ProjectileKind::Clone {
                            owner: idx,
                            offset: off,
                            fire_timer: fire_interval, // 首发延后一个间隔
                            fire_cd: fire_interval,
                            fire_dmg: fb_dmg,
                            remaining: duration,
                        },
                        pos: ppos + off,
                        alive: true,
                    });
                }
            }
            SkillEffect::Unimplemented => {
                // 未实现技能的占位：不落地效果（仅消耗施法与冷却）
            }
        }
    }
}

/// 返回 `pos` 处半径 `radius` 内最近的存活玩家（排除 `owner`），给出 `(玩家 id, 指向玩家的方向向量)`。
fn nearest_hit(players: &[Player], pos: Vec2, owner: u32, radius: Fix64) -> Option<(u32, Vec2)> {
    let owner_team = players.iter().find(|p| p.id == owner).map(|p| p.team);
    let mut best: Option<(Fix64, u32)> = None;
    for p in players.iter() {
        if !p.alive || p.id == owner || Some(p.team) == owner_team {
            continue;
        }
        let d = p.pos - pos;
        let d_sq = d.length_squared();
        let rr = (radius + p.radius) * (radius + p.radius);
        if d_sq <= rr && best.map(|(bd, _)| d_sq < bd).unwrap_or(true) {
            best = Some((d_sq, p.id));
        }
    }
    best.and_then(|(_, id)| {
        let owner_idx = players.iter().position(|p| p.id == id)?;
        Some((id, players[owner_idx].pos - pos))
    })
}

/// 098c `Mb`：逐帧制导目标失效后，在 `W098B_REFIND_RADIUS` 内重找**最近的敌方**单位
/// （S003 追踪弹 / S016 弹跳弹共用 `mb`/`Mb`）。返回单位 id。
fn nearest_enemy_within(players: &[Player], pos: Vec2, owner: u32, radius: Fix64) -> Option<u32> {
    let oteam = players.get(owner as usize).map(|p| p.team);
    let r2 = radius * radius;
    let mut best: Option<(Fix64, u32)> = None;
    for p in players.iter() {
        if !p.alive || p.id == owner || Some(p.team) == oteam {
            continue;
        }
        let d2 = (p.pos - pos).length_squared();
        if d2 <= r2 && best.map(|(b, _)| d2 < b).unwrap_or(true) {
            best = Some((d2, p.id));
        }
    }
    best.map(|(_, id)| id)
}

/// 同 `nearest_hit`，但**不排除友军**（红链 S019B：链到友军/柱子时引发闪电，098c `sc`）。
fn nearest_hit_any(players: &[Player], pos: Vec2, owner: u32, radius: Fix64) -> Option<(u32, Vec2)> {
    nearest_hit_any_opt(players, pos, owner, radius, false)
}

/// `nearest_hit_any` 的**含施法者本人**版本。
///
/// 098c 里只有 S014B（削弱）在 `ic` 置位 `bv/Nv` 后能命中**自己**（碰撞条件
/// `(bv[gX] and nv[fA]==1) or (bv[fA] and nv[gX]==1)` 允许同主碰撞；tooltip：
/// “If the missile hits friendly units, **including yourself**…”）——其余技能均排除施法者。
fn nearest_hit_any_incl_owner(players: &[Player], pos: Vec2, owner: u32, radius: Fix64) -> Option<(u32, Vec2)> {
    nearest_hit_any_opt(players, pos, owner, radius, true)
}

fn nearest_hit_any_opt(players: &[Player], pos: Vec2, owner: u32, radius: Fix64, incl_owner: bool) -> Option<(u32, Vec2)> {
    nearest_hit_any_opt_skip(players, pos, owner, radius, incl_owner, None)
}

/// 全参数版：`incl_owner` = 是否也允许撞施法者本人；`skip` = 排除的 id（弹跳弹的“上一跳目标”）。
fn nearest_hit_any_opt_skip(
    players: &[Player],
    pos: Vec2,
    owner: u32,
    radius: Fix64,
    incl_owner: bool,
    skip: Option<u32>,
) -> Option<(u32, Vec2)> {
    let mut best: Option<(Fix64, u32)> = None;
    for p in players.iter() {
        if !p.alive || (!incl_owner && p.id == owner) || Some(p.id) == skip {
            continue;
        }
        let d = p.pos - pos;
        let d_sq = d.length_squared();
        let rr = (radius + p.radius) * (radius + p.radius);
        if d_sq <= rr && best.map(|(bd, _)| d_sq < bd).unwrap_or(true) {
            best = Some((d_sq, p.id));
        }
    }
    best.and_then(|(_, id)| {
        let owner_idx = players.iter().position(|p| p.id == id)?;
        Some((id, players[owner_idx].pos - pos))
    })
}

/// 同 `nearest_hit`，但额外排除一个 `skip` id（供链镖跳跃：不命中上一个目标）。
/// 098c `kb(gX)`(10941): S003 homing-missile damage **grows with flight time**.
/// `Kb = total_life - 2.25 - remaining` (orig `4.5*(1+1.5*.1*ei)-2.25-ev`); if `Kb>0` return
/// `base + 2.5*Kb/2.25`, else `base` (= 6+L, i.e. our `gx`). Max bonus +2.5 near end of life.
pub fn homing_missile_damage(base: Fix64, life_total: Fix64, remaining: Fix64) -> Fix64 {
    let kb_win = (life_total - Fix64::from_num(2.25) - remaining).max(Fix64::ZERO);
    base + Fix64::from_num(2.5) * kb_win / Fix64::from_num(2.25)
}

fn nearest_hit_with_skip(
    players: &[Player],
    pos: Vec2,
    owner: u32,
    radius: Fix64,
    skip: u32,
) -> Option<(u32, Vec2)> {
    let owner_team = players.iter().find(|p| p.id == owner).map(|p| p.team);
    let mut best: Option<(Fix64, u32)> = None;
    for p in players.iter() {
        if !p.alive || p.id == owner || p.id == skip || Some(p.team) == owner_team {
            continue;
        }
        let d = p.pos - pos;
        let d_sq = d.length_squared();
        let rr = (radius + p.radius) * (radius + p.radius);
        if d_sq <= rr && best.map(|(bd, _)| d_sq < bd).unwrap_or(true) {
            best = Some((d_sq, p.id));
        }
    }
    best.and_then(|(_, id)| {
        let owner_idx = players.iter().position(|p| p.id == id)?;
        Some((id, players[owner_idx].pos - pos))
    })
}

/// 射线 `o + t*dir`（`dir` 已单位化）与圆心 `c` 半径 `r` 的首次交点的 `t`。
/// 无交点或从内部出发时返回 `None`。视 dir 单位化以确保 t 即距离。
fn ray_circle_hit(o: Vec2, dir: Vec2, c: Vec2, r: Fix64) -> Option<Fix64> {
    let f = o - c;
    let b = dir.dot(f); // 2b 相当于 -2*(d·(c-o)) 的推导
    let c_dot = f.length_squared() - r * r;
    // t² + 2bt + c = 0
    let disc = b * b - c_dot;
    if disc <= Fix64::ZERO {
        return None;
    }
    let sq = disc.sqrt();
    let t1 = -b - sq;
    let t2 = -b + sq;
    // 取正向且最小的交点（忽略负 t，即物体在起点后方）
    if t1 >= Fix64::ZERO {
        Some(t1)
    } else if t2 >= Fix64::ZERO {
        Some(t2)
    } else {
        None
    }
}

/// 从 `from` 朝 `target`（可选）的单位方向；无目标或重合时默认 +X。
fn towards(from: Vec2, target: Option<Vec2>) -> Vec2 {
    match target {
        Some(t) => {
            let d = t - from;
            if d.length() > Fix64::ZERO {
                d.normalized()
            } else {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            }
        }
        None => Vec2::new(Fix64::ONE, Fix64::ZERO),
    }
}

/// 点 `p` 是否在线段 [a, b] 附近（距离 <= width）。供束缚线/回拉线扫射判定。
/// 098c `YI` 的链线切割判定：点到**线段所在直线**的垂直距离 `< half_width`，且投影**严格在两端之间**
/// （`cO>0 and cO<rA`，矩形而非圆角；`Lr=75`）。注意：**不**加目标半径。
fn point_in_chain_beam(p: Vec2, a: Vec2, b: Vec2, half_width: Fix64) -> bool {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq <= Fix64::ZERO {
        return (p - a).length_squared() <= half_width * half_width;
    }
    let pa = p - a;
    let t = pa.dot(ab);
    if t <= Fix64::ZERO || t >= len_sq {
        return false; // 098c `cO>0 and cO<rA`：严格在两端之间
    }
    let cross = (pa.x * ab.y - pa.y * ab.x).abs();
    let len = len_sq.sqrt();
    cross < half_width * len
}

/// 098c `Lr = 75`：链线切割的固定半宽（war3 单位）。
const CHAIN_BEAM_HALF_WIDTH: f64 = 75.0;

fn magma_blast_radius(radius: Fix64, range_mastery: u8) -> Fix64 {
    ((Fix64::from_num(128 + 40 * u32::from(range_mastery)) + radius) / 200).sqrt() * 200
}

fn fireball_blast(range_mastery: u8) -> (Option<Fix64>, Fix64) {
    let xi = f64::from(range_mastery);
    let radius = (range_mastery > 0).then(|| Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi)));
    (radius, Fix64::from_num(0.15 * xi))
}

fn queue_fireball_blast(projectile: &Projectile, center: Vec2, blasts: &mut Vec<ExpiryBlast>) {
    if let ProjectileKind::W098b {
        is_fireball: true, blast: Some(radius), blast_dmg, kb_ji, blast_floor, ..
    } = projectile.kind
    {
        blasts.push((projectile.owner, center, radius, blast_dmg, kb_ji, blast_floor, None));
    }
}

fn circle_entry(offset: Vec2, dir: Vec2, length: Fix64, radius: Fix64, shield: bool) -> Option<Fix64> {
    let reach = radius + length;
    if offset.x.abs() > reach || offset.y.abs() > reach {
        return None;
    }
    let forward = offset.dot(dir);
    let radius_sq = radius * radius;
    if offset.length_squared() < radius_sq {
        // A projectile already leaving a shield should keep moving out.
        return (forward >= Fix64::ZERO || !shield).then_some(Fix64::ZERO);
    }
    if forward <= Fix64::ZERO {
        return None;
    }
    let side = offset.dot(dir.perp());
    let depth_sq = radius_sq - side * side;
    if depth_sq <= Fix64::ZERO {
        return None;
    }
    let distance = (forward - depth_sq.sqrt()).max(Fix64::ZERO);
    (distance <= length).then_some(distance)
}

fn point_near_segment(p: Vec2, a: Vec2, b: Vec2, width: Fix64) -> bool {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq <= Fix64::ZERO {
        return (p - a).length_squared() <= width * width;
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(Fix64::ZERO, Fix64::ONE);
    let proj = a + ab * t;
    (p - proj).length_squared() <= width * width
}

/// 098c 招架 `MI` 的冲量幅度（`MI(nr,Vr,4.5,..)` / `MI(Vr,nr,2.25,..)`）。
/// 098c 里 `MI` 把 `HX` 经 `(100+gn)*HX*Gn*hn*.03*Hn` 转成每帧速度；我们换算到自有的冲量尺度
/// （参考 kick `push_power=150` 对应伤害 5.4）→ 4.5→125、2.25→62.5（保持 2:1）。
const PARRY_KB_ATTACKER: f64 = 125.0;
const PARRY_KB_SELF: f64 = 62.5;

/// 098c `SI`/`pI` 的基础 AoE 半径（`pe = 0xA0 = 160`）；实际 = 本值 × (1 + 0.12 × 范围精通)。
const SI_RADIUS_BASE: f64 = 160.0;

/// 098c `bA`/`SI`：以 `center` 为圆心的 AoE 伤害（同 `pI`：半径 `pe×(1+.12xi)`，边缘衰减到 `qi`，乘 `Gn`）。
fn splash_damage(
    players: &mut [Player],
    center: Vec2,
    owner: u32,
    base: Fix64,
    radius: Fix64,
    qi: f64,
    damage_mult: Fix64,
) -> u32 {
    splash_damage_ex(players, center, owner, base, radius, qi, damage_mult, None, |_, _| {})
}

/// `splash_damage` 内核（§21.1）：额外 `exclude_victim` = **排除直击者**（098c `sI`→`pI` 的 `Iv` 位集语义）。
#[allow(clippy::too_many_arguments)]
fn splash_damage_ex(
    players: &mut [Player],
    center: Vec2,
    owner: u32,
    base: Fix64,
    radius: Fix64,
    qi: f64,
    damage_mult: Fix64,
    exclude_victim: Option<u32>,
    mut after_hit: impl FnMut(&mut Player, Fix64),
) -> u32 {
    let mut hits: u32 = 0;
    let owner_team = players.get(owner as usize).map(|p| p.team);
    for p in players.iter_mut() {
        if !p.alive || p.id == owner || Some(p.team) == owner_team || Some(p.id) == exclude_victim {
            continue;
        }
        let dist = (p.pos - center).length();
        if dist > radius {
            continue;
        }
        let c_o = if radius > Fix64::ZERO {
            1.0 - (dist / radius).to_num::<f64>()
        } else {
            1.0
        };
        let factor = qi + (1.0 - qi) * c_o;
        let dmg = base * Fix64::from_num(factor) * damage_mult;
        p.hp = (p.hp - p.soak_boost(dmg)).max(Fix64::ZERO);
        p.last_hit_by = Some(owner);
        after_hit(p, dmg);
        hits += 1;
    }
    hits
}

/// 成对解析玩家圆球碰撞：把重叠的两球沿中心连线推开，避免相互穿透。
///
/// **无“挤压伤害”**（098c 已实证：重叠只做分离 + 动量交换，不扣血，见 `cc79e8f`）。
/// 本函数只处理**碰撞/接触触发**的交互（098c `hv[unit]` 条件）：踢击命中（`kick`）、
/// 破隐一击（`stealth_extra`）、同队 Burnout、风步招架（`contact_by_enemy`）。
/// 位置修正按半径反比分配（更小的球退得更多），保证确定性与顺序无关地一致。
fn resolve_player_collisions(players: &mut [Player], _dt: Fix64, damage_mult: Fix64, knockback_mult: Fix64) -> Vec<CombatEvent> {
    let mut events: Vec<CombatEvent> = Vec::new();
    let n = players.len();
    for i in 0..n {
        for j in (i + 1)..n {
            if !players[i].alive || !players[j].alive {
                continue;
            }
            let (a, b) = (players[i].clone(), players[j].clone());
            let delta = b.pos - a.pos;
            let dist_sq = delta.length_squared();
            let min_dist = a.radius + b.radius;
            let min_sq = min_dist * min_dist;
            if dist_sq >= min_sq {
                continue;
            }
            let dist = dist_sq.sqrt();
            let overlap = if dist == Fix64::ZERO {
                // 完全重叠的退化情形：给定一个确定方向的推力
                min_dist * Fix64::from_num(0.5)
            } else {
                min_dist - dist
            };
            let dir = if dist == Fix64::ZERO {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            } else {
                delta / dist
            };

            // 位置修正（按半径反比）
            let total = a.radius + b.radius;
            let frac_a = if total == Fix64::ZERO {
                Fix64::from_num(0.5)
            } else {
                b.radius / total
            };
            // a 被向后推 overlap*frac_a，b 被向前推 overlap*(1-frac_a)
            let push_a = dir * (overlap * frac_a);
            let push_b = dir * (overlap * (Fix64::ONE - frac_a));
            players[i].pos -= push_a;
            players[j].pos += push_b;
            // 098c 动量交换（D9 批次2）：等质量（dv=0.5 → 系数 (0.5+0.5+2)/4=1）——
            // 沿碰撞法线交换速度分量（完全弹性）。各自保留切向分量。
            let va_n = players[i].cur_vel.dot(dir);
            let vb_n = players[j].cur_vel.dot(dir);
            if va_n > Fix64::ZERO || vb_n < Fix64::ZERO {
                // 相向或追赶：法向分量交换（a 的法向速度给 b，b 的给 a）
                let va_t = players[i].cur_vel - dir * va_n;
                let vb_t = players[j].cur_vel - dir * vb_n;
                players[i].cur_vel = va_t + dir * vb_n;
                players[j].cur_vel = vb_t + dir * va_n;
            }

            // C2 护盾·反弹：若哪一方带反弹护盾，把撞进来的对方的强制位移/推击镜向反射。
            // 法向量 = (b 指向 a 的方向 / 或 a 指向 b 的方向)。
            let normal_b_to_a = if dist == Fix64::ZERO {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            } else {
                -dir /* 指向 a 的单位向量 */
            };
            let normal_a_to_b = -normal_b_to_a;
            // j 有反弹护盾 → 反射 i 的运动（若 i 在强制位移则反射其 vel）
            if players[j].shield() {
                if let Some(c) = players[i].control.as_mut() {
                    c.vel = crate::fix::mirror_by(c.vel, normal_a_to_b);
                }
            }
            if players[i].shield() {
                if let Some(c) = players[j].control.as_mut() {
                    c.vel = crate::fix::mirror_by(c.vel, normal_b_to_a);
                }
            }

            // （098c 没有“挤压伤害”；玩家重叠只做分离+动量交换，不扣血。）

            // 踢击/撞击效果（冲锋·潜行踢）：携带 kick 的一方撞到敌人，造成技能伤害+击退，并消耗 kick。
            let dir_b_from_a = if dist == Fix64::ZERO {
                Vec2::new(Fix64::ONE, Fix64::ZERO)
            } else {
                delta.normalized()
            };
            // 踢击只对异队生效（098c 冲撞/潜行踢命中「敌人」；同队穿过不触发，B2）。
            if players[i].team != players[j].team {
                // 098c `CA` 是近战/接触命中处理（`hv[unit]=ni`）；我们无自动攻击 → 以「接触」触发招架。
                players[i].contact_by_enemy = Some(players[j].id);
                players[j].contact_by_enemy = Some(players[i].id);
                if let Some(kick) = players[i].kick.take() {
                    // 098c `CA`：命中伤害经 `mI→hI`，乘 `Gn`（= `damage_mult`）。
                    let dmg = kick.push_damage * damage_mult;
                    players[j].hp = (players[j].hp - players[j].soak_boost(dmg)).max(Fix64::ZERO);
                    players[j].last_hit_by = Some(players[i].id);
                    // 击退：伤害 × 受击者精通减免 × Hn（`knockback_mult`）。
                    let imp = kick.push_power
                        * Fix64::from_num(1.0 - players[j].mastery_kb_reduction())
                        * knockback_mult;
                    players[j].push(dir_b_from_a * imp, kick.push_time.to_num::<f64>());
                    // 098c `CA` 按**攻方状态**的额外效果（见 SKILL_STATE_AUDIT §3）：
                    // - `fr`（S010A 冲锋）→ `bA`：范围精通>0 时以攻方为圆心 AoE（×Gn）。
                    // - `Hr`（S012A 燃烧）→ `FX` 自伤（不经 Gn）+ 若范围精通>0 且非冲锋则 AoE（×Gn）。
                    let (apos, aid, burning) = (players[i].pos, players[i].id, players[i].burning);
                    let xi = players[i].mastery[1] as f64;
                    let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                    let qi = 0.15 * xi;
                    if kick.kind == KickKind::WindwalkCharge {
                        players[i].remove_buff(BuffKind::WindwalkStealth);
                        if xi > 0.0 && splash_damage(players, apos, aid, kick.push_damage, radius, qi, damage_mult) > 0 {
                            events.push(CombatEvent::Splash { pos: apos, radius });
                        }
                    } else if burning {
                        players[i].hp = (players[i].hp - kick.push_damage).max(Fix64::ZERO);
                        if xi > 0.0 && splash_damage(players, apos, aid, kick.push_damage, radius, qi, damage_mult) > 0 {
                            events.push(CombatEvent::Splash { pos: apos, radius });
                        }
                    }
                    players[i].remove_buff(BuffKind::Stealth);
                    if kick.kind == KickKind::BurningDash {
                        players[i].control = None;
                        players[i].cur_vel = Vec2::ZERO;
                        players[i].end_burning_dash();
                    }
                }
                if let Some(kick) = players[j].kick.take() {
                    let dmg = kick.push_damage * damage_mult;
                    players[i].hp = (players[i].hp - players[i].soak_boost(dmg)).max(Fix64::ZERO);
                    players[i].last_hit_by = Some(players[j].id);
                    let imp = kick.push_power
                        * Fix64::from_num(1.0 - players[i].mastery_kb_reduction())
                        * knockback_mult;
                    players[i].push(-dir_b_from_a * imp, kick.push_time.to_num::<f64>());
                    let (apos, aid, burning) = (players[j].pos, players[j].id, players[j].burning);
                    let xi = players[j].mastery[1] as f64;
                    let radius = Fix64::from_num(SI_RADIUS_BASE * (1.0 + 0.12 * xi));
                    let qi = 0.15 * xi;
                    if kick.kind == KickKind::WindwalkCharge {
                        players[j].remove_buff(BuffKind::WindwalkStealth);
                        if xi > 0.0 && splash_damage(players, apos, aid, kick.push_damage, radius, qi, damage_mult) > 0 {
                            events.push(CombatEvent::Splash { pos: apos, radius });
                        }
                    } else if burning {
                        players[j].hp = (players[j].hp - kick.push_damage).max(Fix64::ZERO);
                        if xi > 0.0 && splash_damage(players, apos, aid, kick.push_damage, radius, qi, damage_mult) > 0 {
                            events.push(CombatEvent::Splash { pos: apos, radius });
                        }
                    }
                    players[j].remove_buff(BuffKind::Stealth);
                    if kick.kind == KickKind::BurningDash {
                        players[j].control = None;
                        players[j].cur_vel = Vec2::ZERO;
                        players[j].end_burning_dash();
                    }
                }
            } else {
                // 同队接触：燃烧冲刺（S012 A，098c `Hr`）撞队友 → 「Burn out」（098c `lb`）：
                // 对队友造成 `0.45×√(7+范围精通)` 伤害（`xi`=范围精通）；冲刺者熄火（清 Hr、停位移）。
                for (burner, ally) in [(i, j), (j, i)] {
                    if players[burner].burning && players[burner].alive && players[ally].alive {
                        let xi = players[ally].mastery[1] as f64;
                        let dmg = Fix64::from_num(0.45 * (7.0 + xi).sqrt());
                        players[ally].hp = (players[ally].hp - players[ally].soak_boost(dmg)).max(Fix64::ZERO);
                        players[ally].last_hit_by = Some(players[burner].id);
                        players[burner].end_burning_dash();
                        players[burner].control = None;
                        players[burner].cur_vel = Vec2::ZERO;
                        events.push(CombatEvent::Burnout { owner: players[burner].id, pos: players[burner].pos });
                        break;
                    }
                }
            }
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Fix64, b: f64, tol: f64) -> bool {
        (a.to_num::<f64>() - b).abs() < tol
    }

    /// S012B 凤凰（098c `UB` 普通分支）：**非**疾风步状态时，移动指令只把冲刺转向
    /// （`bO(gX, 18×0.5^(v/20))`），不发射凤凰弹。
    #[test]
    fn s012b_phoenix_duration_scales_with_jn_and_steering_is_additive() {
        let mut world = World::new(2, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        world.players[0].item_fx.buff_dur_mult = 1.5;
        world.players[1].pos = Vec2::new(d60(50.0), d60(50.0));
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let rem = world.players[0].phoenix_remaining.to_num::<f64>();
        assert!(rem > 4.6 && rem <= 4.65, "3.1*1.5 minus one tick expected ~4.63, got {rem}");
        let v0 = world.players[0].cur_vel.length();
        // 同一个 set_target，但没有新点地边沿 → 不应追加。
        world.step(
            vec![
                PlayerInput { set_target: Some(Vec2::new(d60(8.0), Fix64::ZERO)), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let v1 = world.players[0].cur_vel.length();
        assert!(v1 < v0, "normal ground movement should reduce the boost ({v0} -> {v1})");
        // 新点地边沿 → 追加 bO 速度。
        world.step(
            vec![
                PlayerInput { set_target: Some(Vec2::new(d60(8.0), Fix64::ZERO)), phoenix_order: true, ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let v2 = world.players[0].cur_vel.length();
        assert!(v2 > v1, "new order should add bO velocity, {v1} -> {v2}");
    }

    #[test]
    fn s012b_phoenix_fixed_point_steering_matches_reference_curve() {
        let mut previous = Fix64::from_num(600);
        for units_per_second in (0..=30_000).step_by(7) {
            let velocity = Vec2::new(Fix64::from_num(units_per_second), Fix64::ZERO);
            let actual = phoenix_turn_impulse(velocity);
            let expected = 600.0 * 0.5_f64.powf(f64::from(units_per_second) * 3.0 / 2000.0);
            assert!(actual >= Fix64::ZERO && actual <= previous);
            assert!((actual.to_num::<f64>() - expected).abs() < 0.0002,
                "speed {units_per_second}: expected {expected}, got {actual}");
            previous = actual;
        }
        let delta = Fix64::from_num(0.00001);
        for exponent in 1..42 {
            let boundary = Fix64::from_num(2000 * exponent) / 3;
            let below = phoenix_turn_impulse(Vec2::new(boundary - delta, Fix64::ZERO));
            let above = phoenix_turn_impulse(Vec2::new(boundary + delta, Fix64::ZERO));
            assert!(below >= above, "impulse increased at exponent {exponent}");
        }
        let diagonal = Vec2::new(Fix64::from_num(30_000), Fix64::from_num(30_000));
        assert_eq!(phoenix_turn_impulse(diagonal), Fix64::ZERO);
    }

    #[test]
    fn s012b_phoenix_steering_counts_knockback_in_current_velocity() {
        let mut world = World::new(1, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].phoenix_remaining = Fix64::ONE;
        let forward = Vec2::new(Fix64::from_num(2000) / 3, Fix64::ZERO);
        world.players[0].cur_vel = forward;

        for (knockback, expected) in [(Vec2::ZERO, 300), (forward, 150), (-forward, 600)] {
            let mut world = world.clone();
            world.players[0].kb_vel = knockback;
            // 隔离点地冲量，不混入本帧的自走加速度。
            world.step(vec![PlayerInput {
                set_target: Some(Vec2::new(Fix64::from_num(1000), Fix64::ZERO)),
                phoenix_order: true,
                ..Default::default()
            }], Fix64::ZERO);
            let impulse = (world.players[0].cur_vel - forward).x;
            assert!((impulse - Fix64::from_num(expected)).abs() < Fix64::from_num(0.001),
                "knockback {knockback:?}: expected {expected}, got {impulse}");
        }
    }

    #[test]
    fn audit_phoenix_cast_at_current_position_has_no_impulse() {
        let mut world = World::new(1, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].cur_vel = Vec2::ZERO;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        execute_effects(&mut world, &[(0, SkillId::S012, Some(Vec2::ZERO))]);
        assert!(world.players[0].phoenix_remaining > Fix64::ZERO, "phoenix must activate");
        assert_eq!(world.players[0].cur_vel, Vec2::ZERO, "zero target vector must not add an impulse");
    }

    #[test]
    fn audit_phoenix_cast_preserves_active_windwalk_b() {
        let mut world = World::new(1, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].forms[SkillId::S010.as_u32() as usize] = true;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(vec![PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() }], dt);
        for _ in 0..120 {
            if world.players[0].windwalk_state > Fix64::ZERO && !world.players[0].caster.is_busy() { break; }
            world.step(vec![PlayerInput::default()], dt);
        }
        assert!(world.players[0].windwalk_state > Fix64::ZERO && !world.players[0].caster.is_busy(), "windwalk B active and ready to cast");
        let phoenix = (SkillId::S012, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO)));
        for queued in [false, true] {
            let mut world = world.clone();
            let input = if queued {
                PlayerInput { queued: vec![Cmd::Cast(phoenix.0, phoenix.1)], ..Default::default() }
            } else {
                PlayerInput { cast: Some(phoenix), ..Default::default() }
            };
            world.step(vec![input], dt);
            assert!(world.players[0].caster.is_busy(), "phoenix cast accepted (queued={queued})");
            assert!(world.players[0].windwalk_state > Fix64::ZERO, "casting phoenix must preserve windwalk B (queued={queued})");
            for _ in 0..120 {
                if world.players[0].phoenix_remaining > Fix64::ZERO && !world.players[0].caster.is_busy() { break; }
                world.step(vec![PlayerInput::default()], dt);
            }
            assert!(world.players[0].phoenix_remaining > Fix64::ZERO);
            assert!(world.players[0].stealth());
            let target = world.players[0].pos + Vec2::new(Fix64::from_num(500), Fix64::ZERO);
            world.step(vec![PlayerInput { set_target: Some(target), phoenix_order: true, ..Default::default() }], dt);
            assert_eq!(world.projectiles.len(), 1);
        }
    }

    #[test]
    fn phoenix_then_windwalk_b_can_spawn_missile_through_casts() {
        let mut world = World::new(1, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].forms[SkillId::S010.as_u32() as usize] = true;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        let goal = Vec2::new(Fix64::from_num(500), Fix64::ZERO);
        world.step(vec![PlayerInput { cast: Some((SkillId::S012, Some(goal))), ..Default::default() }], dt);
        for _ in 0..120 {
            if world.players[0].phoenix_remaining > Fix64::ZERO && !world.players[0].caster.is_busy() { break; }
            world.step(vec![PlayerInput::default()], dt);
        }
        assert!(world.players[0].phoenix_remaining > Fix64::ZERO && !world.players[0].caster.is_busy(), "phoenix active and ready");
        world.step(vec![PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() }], dt);
        for _ in 0..120 {
            if world.players[0].windwalk_state > Fix64::ZERO && !world.players[0].caster.is_busy() { break; }
            world.step(vec![PlayerInput::default()], dt);
        }
        assert!(world.players[0].phoenix_remaining > Fix64::ZERO && world.players[0].windwalk_state > Fix64::ZERO, "both states must overlap");
        let target = world.players[0].pos + Vec2::new(Fix64::from_num(500), Fix64::ZERO);
        world.step(vec![PlayerInput { set_target: Some(target), phoenix_order: true, ..Default::default() }], dt);
        assert!(world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })), "point order must spawn a missile");
        assert_eq!(world.players[0].phoenix_remaining, Fix64::ZERO);
        assert_eq!(world.players[0].windwalk_state, Fix64::ZERO);
        assert!(!world.players[0].stealth());
        assert!(!world.players[0].parry_ready);
        let target = world.players[0].pos + Vec2::new(Fix64::ZERO, Fix64::from_num(500));
        world.step(vec![PlayerInput { set_target: Some(target), phoenix_order: true, ..Default::default() }], dt);
        assert_eq!(world.projectiles.len(), 1, "a second point order must not launch a second missile");
        assert_eq!(world.players[0].move_target, Some(target), "the second order must still move the player");
    }

    #[test]
    fn s012b_phoenix_end_preserves_velocity() {
        let mut world = World::new(2, 1012);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        world.players[1].pos = Vec2::new(d60(50.0), d60(50.0));
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let moving = vec![
            PlayerInput { set_target: Some(Vec2::new(d60(50.0), d60(50.0))), ..Default::default() },
            PlayerInput::default(),
        ];
        let mut seen = false;
        for _ in 0..300 {
            world.step(moving.clone(), dt);
            if seen && world.players[0].phoenix_remaining == Fix64::ZERO {
                break;
            }
            seen |= world.players[0].phoenix_remaining > Fix64::ZERO;
        }
        let v = world.players[0].cur_vel.length();
        assert!(seen, "phoenix should start");
        assert!(v > Fix64::from_num(100.0), "after Phoenix, normal movement continues (got {v:?})");
    }

    #[test]
    fn s012b_phoenix_redirect_without_windwalk_steers_only() {
        let mut world = World::new(2, 1010);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        world.players[1].pos = Vec2::new(d60(20.0), d60(20.0));
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let before = world.players[0].pos;
        world.step(vec![
            PlayerInput { set_target: Some(Vec2::new(Fix64::ZERO, d60(8.0))), phoenix_order: true, ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..10 {
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(
            !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })),
            "非疾风步状态不应发弹"
        );
        // 冲刺应转向 +y（原为 +x）。
        assert!(world.players[0].pos.y > before.y, "转向后应向 +y 移动");
    }

    // ===== 测试尺度换算辅助（098b 过渡，PORT_098B_DECISIONS.md D4） =====
    // 世界已切 war3 尺度而测试直觉仍是旧（Unity demo 微缩）尺度：空间字面量经此换算，
    // 测试语义（机制验证）不变。legacy_scale_def 删除（名册替换完成）时一并清理。
    /// 旧尺度距离/坐标 → war3 尺度（×60 = 1200/20）。
    fn d60(x: f64) -> Fix64 {
        Fix64::from_num(x * 60.0)
    }
    /// 距离语义的 near：期望与容差同为旧尺度，×60 后比较。
    fn near_d(a: Fix64, b: f64, tol: f64) -> bool {
        near(a, b * 60.0, tol * 60.0)
    }

    #[test]
    fn movement_stops_at_target() {
        let mut world = World::new(1, 1);
        world.obstacles.clear(); // 本测试只验证移动到目标，不依赖随机柱子（避免挡路）
        // 固定起点，避免随机布局影响断言
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO);
        for _ in 0..240 {
            world.step(vec![PlayerInput { set_target: Some(target), ..Default::default() }], dt);
        }
        // 一定时间后应到达目标点附近
        let p = &world.players[0];
        assert!(near(p.pos.x, 3.0, 0.5));
        assert!(near(p.pos.y, 0.0, 0.5));
    }

    #[test]
    fn out_of_bounds_drains_hp() {
        let mut world = World::new(1, 1);
        // 直接把玩家放在场地很边缘
        world.players[0].pos = Vec2::new(d60(20.5), d60(20.5));
        let dt = Fix64::from_num(1.0 / 60.0);
        let hp_before = world.players[0].hp;
        for _ in 0..60 {
            world.step(vec![PlayerInput::default()], dt);
        }
        assert!(world.players[0].hp < hp_before);
    }

    #[test]
    fn collisions_push_apart_deterministically() {
        let mut a = World::new(2, 42);
        a.players[0].pos = Vec2::new(Fix64::ONE, Fix64::ZERO);
        a.players[1].pos = Vec2::new(-Fix64::ONE, Fix64::ZERO);
        let dt = Fix64::from_num(1.0 / 60.0);
        for _ in 0..120 {
            a.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }

        let mut b = a.clone();
        // 相同输入必须得到逐位一致的结果
        for _ in 0..60 {
            b.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
            a.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        for i in 0..2 {
            assert_eq!(a.players[i].pos, b.players[i].pos);
        }
        // 两个堆叠的球应被推得彼此远离
        let d = a.players[0].pos - a.players[1].pos;
        let min = a.players[0].radius + a.players[1].radius;
        assert!(d.length_squared() >= min * min || !a.players[0].alive || !a.players[1].alive);
    }

    // 审计场景：记录待修复行为，修复方案确定后取消 ignore。
    #[test]
    #[ignore = "audit: coincident players remain overlapping after one pass"]
    fn audit_collision_coincident_players_separate_in_one_pass() {
        let mut world = World::new(2, 42);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::ZERO;
        resolve_player_collisions(&mut world.players, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        let distance = (world.players[1].pos - world.players[0].pos).length();
        assert!(distance >= world.players[0].radius + world.players[1].radius);
    }

    #[test]
    #[ignore = "audit: separating players exchange velocity"]
    fn audit_collision_separating_players_keep_velocity() {
        let mut world = World::new(2, 42);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::ONE, Fix64::ZERO);
        world.players[0].cur_vel = Vec2::new(Fix64::from_num(5), Fix64::ZERO);
        world.players[1].cur_vel = Vec2::new(Fix64::from_num(10), Fix64::ZERO);
        resolve_player_collisions(&mut world.players, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        assert_eq!(world.players[0].cur_vel.x, Fix64::from_num(5));
        assert_eq!(world.players[1].cur_vel.x, Fix64::from_num(10));
    }

    #[test]
    #[ignore = "audit: sequential collision resolution depends on player ordering"]
    fn audit_collision_three_players_permutation_invariant() {
        let mut a = World::new(3, 42).players;
        for (i, player) in a.iter_mut().enumerate() {
            player.pos = Vec2::new(Fix64::from_num(i * 30), Fix64::ZERO);
            player.team = 0;
        }
        let mut b = a.clone();
        b.reverse();
        resolve_player_collisions(&mut a, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        resolve_player_collisions(&mut b, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        b.reverse();
        for (left, right) in a.iter().zip(&b) {
            assert_eq!(left.pos, right.pos, "player {} position depends on processing order", left.id);
        }
    }

    #[test]
    #[ignore = "audit: knockback velocity does not participate in player momentum exchange"]
    fn audit_collision_knockback_can_transfer_momentum() {
        let mut players = World::new(2, 42).players;
        players[0].pos = Vec2::ZERO;
        players[1].pos = Vec2::new(Fix64::from_num(40), Fix64::ZERO);
        players[0].kb_vel = Vec2::new(Fix64::from_num(100), Fix64::ZERO);
        players[0].cur_vel = Vec2::ZERO;
        players[1].cur_vel = Vec2::ZERO;
        players[1].kb_vel = Vec2::ZERO;
        resolve_player_collisions(&mut players, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        assert!(players[1].cur_vel.x > Fix64::ZERO || players[1].kb_vel.x > Fix64::ZERO);
    }

    #[test]
    fn rock_damages_victim_after_windup_and_fuse() {
        let mut world = World::new(2, 7);
        let dt = Fix64::from_num(1.0 / 60.0);
        // 施法者固定，受害者放在落点附近
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);

        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        // 玩家0 施放 E1 掷石到 (3,0)；玩家1 不动
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::Rock, Some(Vec2::new(d60(3.0), Fix64::ZERO)))),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        // 前摇 0.2s + fuse 0.7s，跑足够时间让石头爆炸
        for _ in 0..90 {
            world.step(input.clone(), dt);
            // 玩家0 前摇期间不动（无移动目标），避免误判
        }
        // 施法者满血（掷石不伤自己），受害者应已受伤且可能被击退
        assert_eq!(world.players[0].hp, hp0, "施法者不应自伤");
        assert!(world.players[1].hp < hp1, "受害者应受到爆炸伤害");
    }

    #[test]
    fn lightning_hits_enemy_along_ray() {
        let mut world = World::new(2, 8);
        world.obstacles.clear(); // 清除随机柱子，避免挡雷电射线
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        // 玩家0 施放 D1 雷电指向 (3,0)；受害者在射线路径上。
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::TestLightning, Some(Vec2::new(d60(3.0), Fix64::ZERO)))),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        // 前摇 0.1s，跑足够帧数完成施法。
        let mut saw_bolt = false;
        for _ in 0..20 {
            world.step(input.clone(), dt);
            if !world.lightning_visual.is_empty() {
                saw_bolt = true; // 闪电射线可视化痕迹至少出现过一次（客户端据此画线）
            }
        }
        assert_eq!(world.players[0].hp, hp0, "施法者不应自伤");
        assert!(world.players[1].hp < hp1, "雷电应命中路径上的敌人并造成伤害");
        assert!(saw_bolt, "施放雷电后应设置 lightning_visual（供 client 画闪电线）");
    }

    #[test]
    fn swap_teleports_onto_empty_point() {
        let mut world = World::new(2, 8);
        world.obstacles.clear(); // 清随机柱子：否则敌人可能被柱子分离推开，误判为"被移动"
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人在远处，目标点 (3,0) 无敌人。
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::TestSwap, Some(Vec2::new(d60(3.0), Fix64::ZERO)))),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        for _ in 0..20 {
            world.step(input.clone(), dt);
        }
        // 目标点无敌人 → 自身瞬移到 (3,0)。
        assert!(near_d(world.players[0].pos.x, 3.0, 0.3), "换位应瞬移到目标点，实际 {:?}", world.players[0].pos);
        // 敌人不受影响。
        assert!(near_d(world.players[1].pos.x, 8.0, 0.5), "远处敌人不应被移动");
    }

    #[test]
    fn swap_exchanges_position_with_enemy() {
        let mut world = World::new(2, 8);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人恰好站在目标点 (3,0)。
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::TestSwap, Some(Vec2::new(d60(3.0), Fix64::ZERO)))),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        for _ in 0..20 {
            world.step(input.clone(), dt);
        }
        // 施法者到敌人位置，敌人被换到施法者原位置。
        assert!(near_d(world.players[0].pos.x, 3.0, 0.3), "施法者应到敌人位置，实际 {:?}", world.players[0].pos);
        assert!(near(world.players[1].pos.x, 0.0, 0.3), "敌人应被换到施法者原位置，实际 {:?}", world.players[1].pos);
    }

    #[test]
    fn blink_teleports_toward_target() {
        let mut world = World::new(1, 9);
        world.obstacles.clear(); // 本测试只验证闪烁，清掉随机柱子避免挡路
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        let far = Vec2::new(d60(100.0), Fix64::ZERO);
        // R1 闪烁：前摇为 0（DEF_ZERO 的 rock 有 0.2 前摇，但 blink growth 用 DEF_ZERO windup_base=0）
        let input = vec![PlayerInput {
            cast: Some((SkillId::Blink, Some(far))),
            ..Default::default()
        }];
        // 跑几帧：windup(0) + recovery(0.1) 后瞬移完成
        for _ in 0..10 {
            world.step(input.clone(), dt);
        }
        // 应已瞬移到 max_distance(6) 方向
        assert!(near_d(world.players[0].pos.x, 6.0, 0.3), "瞬移距离应为 6，实际 {:?}", world.players[0].pos);
    }

    #[test]
    fn cannot_walk_while_casting() {
        let mut world = World::new(1, 11);
        world.obstacles.clear();
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        // 选一个前摇非零的技能（Rock：前摇 0.2s）
        let cast_input = PlayerInput {
            cast: Some((SkillId::Rock, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)))),
            ..Default::default()
        };
        // 开始施法 + 同帧还给了移动目标(3,0)；施法应优先使移动无效
        let mut start = vec![PlayerInput {
            set_target: Some(Vec2::new(Fix64::from_num(3.0), Fix64::ZERO)),
            ..cast_input
        }];
        let x0 = world.players[0].pos.x;
        // 前摇期间（约 12 帧）玩家不应位移
        for _ in 0..12 {
            let input = std::mem::take(&mut start);
            world.step(input, dt);
            start = vec![PlayerInput {
                cast: None,
                set_target: Some(Vec2::new(Fix64::from_num(3.0), Fix64::ZERO)),
                ..Default::default()
            }];
        }
        assert!(
            near(world.players[0].pos.x, x0.to_num::<f64>(), 1e-3),
            "施法(前摇)期间不应移动，位置应从 {} 变到 {:?}",
            x0.to_num::<f64>(),
            world.players[0].pos
        );
    }

    #[test]
    fn blink_cancels_previous_movement_order() {
        let mut world = World::new(1, 13);
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        let far = Vec2::new(d60(100.0), Fix64::ZERO);
        // 第一帧：给了“很远”的移动目标 + 施放闪烁。施法应取消旧的移动命令并瞬移到 (6,0)。
        let first = vec![PlayerInput {
            set_target: Some(far),
            cast: Some((SkillId::Blink, Some(far))),
            ..Default::default()
        }];
        world.step(first, dt);
        // 之后（正确客户端）不再下发旧移动目标。
        let rest = vec![PlayerInput::default()];
        for _ in 1..12 {
            world.step(rest.clone(), dt);
        }
        // 落地后应立即停在瞬移点，不应继续朝 (100,0) 走
        let p = &world.players[0];
        assert!(
            near_d(p.pos.x, 6.0, 0.3),
            "闪烁落地后不应继续走向旧目标，位置应为 ~6，实际 {:?}",
            p.pos
        );
    }

    /// 客户端协议的真实形态：**施法与移动都是持续电平量**（每帧同时下发 `set_target` + `cast`）。
    /// 既有回归测试在施法后就不再下发目标，掩盖了这个组合；这里按真实协议连续下发。
    ///
    /// 契约：移动中按技能 → 立刻开始施法；并且**施法中不再接受重发的旧移动目标**
    /// （客户端只在观察到 busy 那一帧才清自己的 `player_target`，网络下有 RTT，
    ///   所以 host 侧必须自己保证「施法锁住走位」）。
    #[test]
    fn cast_wins_over_continuously_resent_move_target() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let far = Vec2::new(d60(100.0), Fix64::ZERO);
        let mut w = World::new(1, 33);
        w.obstacles.clear();
        w.players[0].pos = Vec2::ZERO;
        for _ in 0..10 {
            w.step(vec![PlayerInput { set_target: Some(far), ..Default::default() }], dt);
        }
        assert!(w.players[0].pos.x > Fix64::ZERO, "应先开始移动");

        // 移动中按技能：每帧**继续**下发同一个移动目标 + 施法请求。
        let mut started = false;
        for _ in 0..20 {
            w.step(
                vec![PlayerInput {
                    set_target: Some(far),
                    cast: Some((SkillId::Blink, Some(far))),
                    ..Default::default()
                }],
                dt,
            );
            if w.players[0].caster.is_busy() {
                started = true;
                break;
            }
        }
        assert!(started, "移动中施法应当直接开始（不应要求先停下）");
        assert!(w.players[0].move_target.is_none(), "施法成功应当清掉移动目标");

        // 后续帧仍然持续下发旧移动目标：**施法进行中**角色必须停住。
        // （施法结束后重新接受移动是正确的，所以只在 busy 期间断言。）
        let mut xs = Vec::new();
        for _ in 0..12 {
            if !w.players[0].caster.is_busy() {
                break;
            }
            w.step(
                vec![PlayerInput {
                    set_target: Some(far),
                    cast: Some((SkillId::Blink, Some(far))),
                    ..Default::default()
                }],
                dt,
            );
            xs.push(w.players[0].pos.x.to_num::<f64>());
        }
        assert!(xs.len() >= 2, "施法应至少持续几帧");
        let total = (xs[xs.len() - 1] - xs[0]).abs();
        assert!(
            total < 6.0,
            "施法进行中不应持续走向旧目标（{} 帧共 {total:.2}）",
            xs.len()
        );
    }

    #[test]
    fn move_target_is_level_blank_frames_dont_drop_it_and_cast_clears_it() {
        // 批 A 依赖的两条 world 契约（曾把移动目标改成 take() 的那版方案的回归反例）：
        //   1) 移动目标是**电平量**：一旦 set_target 设置过，后续空输入帧（set_target=None）
        //      绝不能把它清掉 —— 否则在帧同步下，移动指令只发一次、被 host 输入缓存覆盖后
        //      就永久丢失（表现为“要点好几次右键才成功”）。
        //   2) 施法成功会清 move_target；此后若不再下发新目标（None），角色保持停住、
        //      不再自动走向旧目标（问题 1）。
        let dt = Fix64::from_num(1.0 / 60.0);
        let far = Vec2::new(d60(100.0), Fix64::ZERO);

        // (1) 电平量不丢：设置移动目标后，连续空输入帧不应把它清掉。
        let mut a = World::new(1, 31);
        a.obstacles.clear();
        a.players[0].pos = Vec2::ZERO;
        a.step(
            vec![PlayerInput { set_target: Some(far), ..Default::default() }],
            dt,
        );
        assert!(a.players[0].move_target.is_some(), "设置后应有移动目标");
        for _ in 0..8 {
            a.step(vec![PlayerInput::default()], dt); // set_target=None
        }
        assert!(
            a.players[0].move_target.is_some(),
            "空输入帧不应清掉移动目标（电平量不丢）"
        );

        // (2) 施法成功清移动；之后不再发目标（None）→ 保持停住，不自动走向旧目标。
        let mut b = World::new(1, 32);
        b.obstacles.clear();
        b.players[0].pos = Vec2::ZERO;
        b.step(
            vec![PlayerInput {
                set_target: Some(far),
                cast: Some((SkillId::Blink, Some(far))),
                ..Default::default()
            }],
            dt,
        );
        assert!(b.players[0].move_target.is_none(), "施法成功应清掉移动目标");
        for _ in 0..30 {
            b.step(vec![PlayerInput::default()], dt); // 施法后不再下发旧目标
        }
        assert!(
            near_d(b.players[0].pos.x, 6.0, 0.5),
            "施法后不应再走向旧目标，位置应为 ~6，实际 {:?}",
            b.players[0].pos
        );
    }

    #[test]
    fn round_over_and_reset_cycle() {
        let mut world = World::new(2, 21);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO; // 站桩存活
        // 玩家1 放到场地外很远，会因出界伤害持续掉血致死；先给它很低血量加速
        world.players[1].hp = Fix64::from_num(1.0);
        world.players[1].pos = Vec2::new(d60(30.0), Fix64::ZERO);
        let input = vec![PlayerInput::default(), PlayerInput::default()];
        let mut guard = 0;
        while !world.round_over() && guard < 600 {
            world.step(input.clone(), dt);
            guard += 1;
        }
        assert!(world.round_over(), "玩家1 应倒地，本局应当结束");
        // 名次：冠军是存活者（玩家0）在前
        let placement = world.placement();
        assert_eq!(placement[0], 0);

        // 重置后可再开下一局
        world.reset_round();
        assert!(!world.round_over());
        assert!(world.alive_count() == 2);
        assert_eq!(world.players[1].hp, world.players[1].max_hp);
    }

    #[test]
    fn dash_strike_charges_and_damages_on_contact() {
        let mut world = World::new(2, 31);
        world.obstacles.clear(); // 清除随机柱子，避免挡冲锋路径
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人堵在冲锋路径前方、但不在初始接触距离（验证冲锋确实移动接近敌人）。
        world.players[1].pos = Vec2::new(Fix64::from_num(4.0), Fix64::ZERO);
        let hp1 = world.players[1].hp;
        // 施放冲锋朝 (20,0) 方向
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::DashStrike, Some(Vec2::new(Fix64::from_num(20.0), Fix64::ZERO)))),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        // 跑若干帧（windup 0.15s + 冲锋途中）
        for _ in 0..30 {
            world.step(input.clone(), dt);
        }
        // 冲锋应让施法者朝目标方向移动（不是原地不动）。
        assert!(world.players[0].pos.x > 2.0, "冲锋应向前冲，实际 {:?}", world.players[0].pos);
        // 敌人应被撞伤（且位置被推开或翻腾）
        assert!(world.players[1].hp < hp1, "冲锋撞击应造成伤害");
    }

    #[test]
    fn stealth_push_damages_on_contact() {
        let mut world = World::new(2, 32);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // war3 尺度下两半径 16：敌人放在接触距离外一点，施法者移动过去撞（踢击语义）。
        //（旧布阵 1.5 距离在 M0 尺度迁移后实为初始重叠，靠挤压伤 0.03 侥幸过测，
        // 已被全局回血 Nn=0.05/s 抵消——顺手把测试修回真意图。）
        world.players[1].pos = Vec2::new(Fix64::from_num(60.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].move_target = Some(Vec2::new(Fix64::from_num(200.0), Fix64::ZERO));
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput {
                cast: Some((SkillId::StealthPush, None)),
                set_target: Some(Vec2::new(Fix64::from_num(200.0), Fix64::ZERO)),
                ..Default::default()
            },
            PlayerInput::default(),
        ];
        // StealthPush windup 0.25s + 移动接触（60 距离 @210/s ≈ 0.29s），跑 1s 足够
        for _ in 0..60 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "潜行踢接触应造成伤害");
        let _ = hp0;
    }

    #[test]
    fn shadow_two_phase_teleport() {
        let mut world = World::new(1, 33);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(Fix64::from_num(5.0), Fix64::ZERO);
        let none = vec![PlayerInput::default()];
        // 第一阶段：放锚（只发一次命令）
        world.step(vec![PlayerInput { cast: Some((SkillId::Shadow, None)), ..Default::default() }], dt);
        // 等待 windup(0)+recovery+冷却走完
        for _ in 0..70 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].shadow_anchor.is_some(), "影身第一阶段应放下锚点");
        let anchor = world.players[0].shadow_anchor.expect("锚点存在");
        // 移动后施放第二阶段：回到锚点
        world.players[0].pos = Vec2::ZERO;
        world.step(vec![PlayerInput { cast: Some((SkillId::Shadow, None)), ..Default::default() }], dt);
        for _ in 0..6 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.players[0].pos, anchor, "影身第二阶段应传回锚点");
    }

    #[test]
    fn shadow_auto_returns_when_window_expires() {
        let mut world = World::new(1, 42);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(Fix64::from_num(5.0), Fix64::ZERO);
        let none = vec![PlayerInput::default()];
        // 放锚
        world.step(vec![PlayerInput { cast: Some((SkillId::Shadow, None)), ..Default::default() }], dt);
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].shadow_anchor.is_some());
        // 走离锚点
        world.players[0].pos = Vec2::ZERO;
        // 记号窗口 2.5s = 150 帧；跑足够久让窗口到期 → 应自动回归到锚点 (5,0)
        for _ in 0..200 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].shadow_anchor.is_none(), "窗口到期应清记号");
        assert!(world.players[0].pos.x > Fix64::from_num(4.0), "到期应自动回归锚点");
    }

    #[test]
    fn fake_two_phase_leaves_decoys_and_teleports() {
        let mut world = World::new(1, 34);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 第一阶段：施放进入「待幻」，不立即留假身。
        world.step(vec![PlayerInput { cast: Some((SkillId::Fake, None)), ..Default::default() }], dt);
        let none = vec![PlayerInput::default()];
        for _ in 0..3 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].fake_active.is_some(), "施放后应处于待幻");
        assert_eq!(world.projectiles.iter().filter(|pr| matches!(pr.kind, ProjectileKind::Decoy { .. })).count(), 0, "待幻阶段不应留假身");
        // 第二阶段：给移动目标 → 本体瞬移 + 原位留 2 个假身。
        world.step(vec![PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(4.0), Fix64::ZERO)), ..Default::default() }], dt);
        let decoys = world.projectiles.iter().filter(|pr| matches!(pr.kind, ProjectileKind::Decoy { .. })).count();
        assert!(decoys >= 2, "幻象应在原位留 2 个假身，实际 {}", decoys);
        assert!(world.players[0].fake_active.is_none(), "触发后应退出待幻");
        // 本体应已沿目标方向瞬移（原点 → 向右移动 2）
        assert!(world.players[0].pos.x > Fix64::from_num(1.0), "本体应向目标方向瞬移");
    }

    #[test]
    fn shield_reflects_and_expires() {
        let mut world = World::new(1, 40);
        let dt = Fix64::from_num(1.0 / 60.0);
        // p0 开反弹护盾。
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.step(vec![PlayerInput { cast: Some((SkillId::Shield, None)), ..Default::default() }], dt);
        let none = vec![PlayerInput::default()];
        for _ in 0..8 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].shield(), "护盾应已激活");
        let hp0 = world.players[0].hp;
        // 手动注入一枚朝 p0 (+x 方向) 飞的 Bullet（owner 用不存在的 99，使它能命中 p0(id=0)），
        // 命中带护盾的 p0 应被反射、不扣血。
        world.projectiles.push(Projectile {
            owner: 99,
            kind: ProjectileKind::Bullet {
                dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                speed: Fix64::from_num(6.0),
                damage: Fix64::from_num(10.0),
                radius: Fix64::from_num(0.6),
                remaining: Fix64::from_num(20.0),
            },
            pos: Vec2::new(Fix64::from_num(-2.0), Fix64::ZERO),
            alive: true,
        });
        let mut reflected_dir = None;
        let mut reflected_owner = None;
        for _ in 0..60 {
            world.step(none.clone(), dt);
            if let Some(p) = world.projectiles.iter().find(|pr| matches!(pr.kind, ProjectileKind::Bullet { .. })) {
                if let ProjectileKind::Bullet { dir, .. } = p.kind {
                    if dir.x < Fix64::ZERO {
                        reflected_dir = Some(dir);
                        reflected_owner = Some(p.owner);
                        break;
                    }
                }
            }
        }
        assert_eq!(world.players[0].hp, hp0, "反弹护盾应弹开直射弹，不扣血");
        let dir = reflected_dir.expect("直射弹应被护盾反向反射");
        // 正面击中（v ∥ n）应**完全反向** `v'=-v`；旧 `mirror_by` 会保持 +x（穿盾）——这是 §F 的关键修正。
        let dx = dir.x.to_num::<f64>();
        let dy = dir.y.to_num::<f64>();
        assert!((dx + 1.0).abs() < 0.05 && dy.abs() < 0.05, "正面撞击应反向 v'=-v，得到 ({dx},{dy})");
        // 098c `fC`：`Vv[Vr]=Vv[nr]` —— 反弹后弹体归属改为盾主（受害者 id=0）。
        assert_eq!(reflected_owner, Some(0), "反弹弹体应改属盾主");
        // 等护盾过期
        for _ in 0..240 {
            world.step(none.clone(), dt);
        }
        assert!(!world.players[0].shield(), "护盾应已过期");
    }

    /// S005 反射盾对 098b 名册弹体（`W098b`）生效：镜面反射 `v'=v−2(v·n)n` + 改归属（098c `fC`）。
    #[test]
    fn shield_reflects_w098b_and_transfers_owner() {
        let mut world = World::new(2, 77);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(2000.0), Fix64::ZERO);
        world.players[0].add_buff(crate::player::BuffKind::Reflect, 5.0);
        let hp0 = world.players[0].hp;
        // 敌方 p1 的火球（Straight / ReflectTransfer）从 +x 侧飞向原点的 p0。
        let dir = Vec2::new(-Fix64::ONE, Fix64::ZERO);
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Straight,
                vel: dir * Fix64::from_num(600.0),
                speed: Fix64::from_num(600.0),
                radius: Fix64::from_num(35.0),
                remaining: Fix64::from_num(2.0),
                life: Fix64::from_num(2.0),
                gx: Fix64::from_num(5.0),
                pillar_dmg: Fix64::from_num(5.0),
                kb_ji: Fix64::ONE,
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: dir,
                out_dist: Fix64::from_num(1200.0),
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::from_num(5.0),
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: true,
                class: ProjClass::ReflectTransfer,
                direct_dmg: None,
                chase: None,
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::new(Fix64::from_num(5.0), Fix64::ZERO),
            alive: true,
        });
        let mut reflected = None;
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..120 {
            world.step(none.clone(), dt);
            if let Some(p) = world.projectiles.iter().find(|pr| matches!(pr.kind, ProjectileKind::W098b { .. })) {
                if let ProjectileKind::W098b { vel, .. } = p.kind {
                    if vel.x > Fix64::ZERO {
                        reflected = Some((vel.x, p.owner));
                        break;
                    }
                }
            }
        }
        assert_eq!(world.players[0].hp, hp0, "反射盾应弹开火球，盾主不扣血");
        let (vx, owner) = reflected.expect("火球应被护盾反射（法向反向 → +x）");
        assert!(vx > Fix64::ZERO, "正面撞击应反向 v'=-v");
        assert_eq!(owner, 0, "反弹后归属应改为盾主");
    }

    /// S005 反射盾**不反射** `Ev==na`(14)（S018 类）弹体（`NoReflect` 类）。
    /// 注：原名为 `shield_does_not_reflect_s009` —— 属误读（`Ev==9` 从未设置，S009 实为可反射），2026-10-10 更正。
    #[test]
    fn shield_does_not_reflect_no_reflect_class() {
        let mut world = World::new(2, 78);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(2000.0), Fix64::ZERO);
        world.players[0].add_buff(crate::player::BuffKind::Reflect, 5.0);
        let hp0 = world.players[0].hp;
        let dir = Vec2::new(-Fix64::ONE, Fix64::ZERO);
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Straight,
                vel: dir * Fix64::from_num(600.0),
                speed: Fix64::from_num(600.0),
                radius: Fix64::from_num(35.0),
                remaining: Fix64::from_num(2.0),
                life: Fix64::from_num(2.0),
                gx: Fix64::from_num(5.0),
                pillar_dmg: Fix64::from_num(5.0),
                kb_ji: Fix64::ONE,
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: dir,
                out_dist: Fix64::from_num(1200.0),
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: true,
                pillar_rest: Fix64::ONE,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::from_num(5.0),
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::NoReflect,
                direct_dmg: None,
                chase: None,
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::new(Fix64::from_num(5.0), Fix64::ZERO),
            alive: true,
        });
        // S018 类不能反射 → 直接命中扣血（与上面反射用例相反）。
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].hp < hp0, "NoReflect 类弹体不应被反射，应直接命中扣血");
    }

    /// S005 反射类别映射对齐 098c `Ev`（`proj_class`）：只有 S018 不反射；S009 可反射。
    #[test]
    fn proj_class_matches_098c_ev() {
        use crate::skill::{SkillId, W098bOnHit, W098bProjKind};
        let s = W098bProjKind::Straight;
        let ki = W098bOnHit::Ki;
        assert_eq!(proj_class(SkillId::S009, false, s, ki), ProjClass::ReflectTransfer, "S009 无 Ev ⇒ 可反射");
        assert_eq!(proj_class(SkillId::S009, true, s, ki), ProjClass::ReflectTransfer);
        assert_eq!(proj_class(SkillId::S018, false, s, ki), ProjClass::NoReflect, "S018 Ev==na ⇒ 不反射");
        assert_eq!(proj_class(SkillId::S018, true, s, ki), ProjClass::NoReflect);
        assert_eq!(proj_class(SkillId::S004, false, W098bProjKind::Boomerang, ki), ProjClass::Boomerang, "S004 Ev==2");
        assert_eq!(proj_class(SkillId::S008, true, s, ki), ProjClass::Magma, "S008B Ev==16");
        assert_eq!(proj_class(SkillId::S019, false, s, W098bOnHit::RedChain), ProjClass::RedChain, "S019 Ev==Xa");
        assert_eq!(proj_class(SkillId::S017, true, s, ki), ProjClass::Twin, "S017B Ev==17");
        // S003（Ev=3）与 S000/S002/S014/S015/S016 等无 Ev ⇒ 改归属反射。
        assert_eq!(proj_class(SkillId::S003, false, W098bProjKind::Homing, ki), ProjClass::ReflectTransfer);
        assert_eq!(proj_class(SkillId::S000, false, s, ki), ProjClass::ReflectTransfer);
    }

    #[test]
    fn boost_lifesteals_half_on_hit() {
        let mut world = World::new(2, 41);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // p0 开疾跑(boost)。
        world.step(vec![
            PlayerInput { cast: Some((SkillId::Boost, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..5 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].has_buff(BuffKind::Boost), "疾跑应已激活");
        let hp0 = world.players[0].hp;
        // 出界扣血：boost 返还一半 → 净扣一半。
        world.players[0].pos = Vec2::new(d60(100.0), Fix64::ZERO);
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        let oob_total = Fix64::from_num(OUT_HURT) * Fix64::from_num(30.0 / 60.0);
        let expected_drop = (oob_total / Fix64::from_num(2)).to_num::<f64>();
        let actual_drop = (hp0 - world.players[0].hp).to_num::<f64>();
        assert!((actual_drop - expected_drop).abs() < 0.5, "boost 应返还一半回血，实际净扣 {} 期望 {}", actual_drop, expected_drop);
    }

    /// S007 急行：吸收 50% 伤害转为移速（098c KR/Qr），吸收上限 sr=3+2L。
    #[test]
    fn s007_haste_absorbs_damage_into_speed() {
        let mut world = World::new(2, 43);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S007, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..3 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].has_buff(BuffKind::Haste), "S007 吸收窗口应激活");
        assert!(world.players[0].s007_absorb > Fix64::ZERO, "初始应有可吸收量（3+2L）");
        assert_eq!(world.players[0].s007_bonus, Fix64::ZERO, "初始吸收转化为 0");
        // 出界受伤 → 吸收一部分，转化为移速加成。
        world.players[0].pos = Vec2::new(d60(100.0), Fix64::ZERO);
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].s007_bonus > Fix64::ZERO, "受伤后应累积移速加成（Qr）");
        assert!(world.players[0].s007_absorb < Fix64::from_num(3.0 + 2.0), "吸收量应减少（sr 上限 3+2L）");
    }

    /// S019B 红链：命中友军 → `YI` 沿线切割的持久链 + 施法者 +100 移速（098c `sc`）。
    /// 注：`YI` 切的是**线上敌人**，友军锚点本身不掉血。
    #[test]
    fn s019b_redchain_lightning_on_ally() {
        let mut world = World::new(2, 47);
        let dt = Fix64::from_num(1.0 / 60.0);
        // p1 与 p0 同队（友军）+ S019 切 B 形态（红链）。
        world.players[1].team = world.players[0].team;
        world.players[0].forms[SkillId::S019.as_u32() as usize] = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..90 {
            world.step(none.clone(), dt);
        }
        let t = world.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { anchor, beam, beam_dps, pull, remaining, .. } => {
                Some((*anchor, *beam, *beam_dps, *pull, *remaining))
            }
            _ => None,
        });
        let (anchor, beam, beam_dps, pull, remaining) = t.expect("红链命中友军应建立持久链");
        assert_eq!(anchor, TetherAnchor::Player(1));
        assert!(beam, "红链命中友军应开 YI 切割");
        assert!(beam_dps > Fix64::ZERO, "YI 切割伤害应 > 0");
        assert_eq!(pull, TetherPull::None, "红链命中友军无拉拽");
        assert!(remaining.is_some(), "红链命中友军应有 4.5×jn 定时断链");
        assert!(world.players[0].has_buff(BuffKind::ChainSpeed(0.0)), "施法者应获 +100 移速");
    }

    #[test]
    fn stone_shot_hits_victim() {
        let mut world = World::new(2, 41);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO); // 挡在直线上
        let hp1 = world.players[1].hp;
        // 施放掷弹（StoneShot=Bullet）朝 (10,0)
        let input = vec![
            PlayerInput { cast: Some((SkillId::StoneShot, Some(Vec2::new(Fix64::from_num(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        // windup 0.15s + 飞行，跑 ~0.5s
        for _ in 0..30 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "直射弹应命中并造成伤害");
        assert_eq!(world.players[1].last_hit_by, Some(0), "击杀来源应为施法者");
    }

    #[test]
    fn fireball_bullet_travels_and_disappears() {
        let mut world = World::new(2, 42);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(d60(5.0), d60(5.0)); // 不在直线上（且在 640 场地内）
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::D2Fireball, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        // 火球朝 (12,0) 直射，射程 14；跑足够长让它飞出/消失
        for _ in 0..90 {
            world.step(input.clone(), dt);
        }
        // 直线方向的敌人没有，所以不应命中远处另一个玩家
        assert_eq!(world.players[1].hp, hp1, "不在直线上的目标不应被命中");
        // 弹体应已（或正在飞行中）；此处只验证逻辑不崩溃、施法者不受伤
        assert!(world.players[0].alive);
    }

    #[test]
    fn missile_homes_and_explodes() {
        let mut world = World::new(2, 43);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(5.0), Fix64::from_num(5.0));
        let hp1 = world.players[1].hp;
        // 导弹点目标：以点击处(敌人附近)锁定最近敌人
        let click = Vec2::new(Fix64::from_num(5.0), Fix64::from_num(5.0));
        let input = vec![
            PlayerInput { cast: Some((SkillId::D3Missile, Some(click))), ..Default::default() },
            PlayerInput::default(),
        ];
        // windup 0.2s + 全速直追 + 爆炸，跑 2s
        for _ in 0..120 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "追踪导弹应命中目标并爆炸");
    }

    #[test]
    fn scatter_line_fans_bullets_at_end() {
        // 单玩家，无敌人干扰，验证撒弹线到终点会爆散出多个扇形子弹。
        let mut world = World::new(1, 44);
        world.obstacles.clear(); // 本测试只验证撒弹，不依赖随机柱子（弹体撞柱会被挡下）
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        let cast_only = vec![
            PlayerInput { cast: Some((SkillId::LineBeam, Some(Vec2::new(Fix64::from_num(30.0), Fix64::ZERO)))), ..Default::default() },
        ];
        // 只施放一次，之后空输入推进。撒弹线约 1.33s 到终点爆散。
        world.step(cast_only, dt);
        let none = vec![PlayerInput::default()];
        let mut max_bullets = 0usize;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            let b = world.projectiles.iter().filter(|pr| matches!(pr.kind, ProjectileKind::Bullet { .. })).count();
            max_bullets = max_bullets.max(b);
        }
        assert!(max_bullets >= 8, "撒弹线到终点应爆散出 8 个扇形子弹，实际峰值 {}", max_bullets);
    }

    #[test]
    fn stealth_push2_ricochets_off_obstacle() {
        let mut world = World::new(1, 46);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.obstacles.clear();
        world.players[0].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO);
        world.players[0].move_target = None;
        // 在 (0,0) 放一根半径 2 的柱子：施放连推后玩家重叠其上会触发重新踢击
        world.obstacles.push(Obstacle::new(Vec2::ZERO, 2.0));
        let cast = vec![PlayerInput { cast: Some((SkillId::StealthPush2, None)), ..Default::default() }];
        world.step(cast, dt);
        let none = vec![PlayerInput::default()];
        // windup 0.25s 后 kick 生效并撞墙消耗 → 应进入 ricochet_pending
        for _ in 0..20 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].ricochet_window > Fix64::ZERO,
            "连推应处于可重踢窗口"
        );
    }

    #[test]
    fn rolling_fireball_dots_enemy_on_contact() {
        let mut world = World::new(2, 45);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人挡在滚动路径上
        world.players[1].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::StoneShot, Some(Vec2::new(Fix64::from_num(20.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        // windup 0.15s + 滚动火球持续接触，跑 1s
        for _ in 0..60 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "滚动火球接触应持续掉血（DoT）");
    }

    /// 回归：弹体必须被柱子（静态圆形障碍）挡住。
    /// 旧代码的 1b 段只判了回旋镖，火球/滚动火球/导弹/香蕉弹等都**直接穿过柱子**打到后面的人。
    /// 现在「会飞行的弹体」一律参与判定：回旋镖反弹、其余撞柱消失。
    #[test]
    fn obstacle_blocks_flying_projectiles() {
        /// 让 player0 朝 +X 发一发滚动火球（掷弹），返回（player1 掉了多少血，场上出现过的火球数）。
        fn fire(with_pillar: bool) -> (Fix64, usize) {
            let mut world = World::new(2, 77);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
            world.obstacles.clear();
            world.sandbox = true; // 不缩圈、不判回合结束，保证只受柱子影响
            world.players[0].pos = Vec2::new(d60(-6.0), Fix64::ZERO);
            world.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
            world.players[0].move_target = None;
            world.players[1].move_target = None;
            if with_pillar {
                world.obstacles.push(Obstacle::new(Vec2::ZERO, 1.5 * 16.0));
            }
            let hp1 = world.players[1].hp;
            let dt = Fix64::from_num(1.0 / 60.0);
            let cast = vec![
                PlayerInput {
                    cast: Some((SkillId::StoneShot, Some(Vec2::new(d60(30.0), Fix64::ZERO)))),
                    ..Default::default()
                },
                PlayerInput::default(),
            ];
            world.step(cast, dt);
            let none = vec![PlayerInput::default(), PlayerInput::default()];
            let mut seen = 0usize;
            for _ in 0..180 {
                world.step(none.clone(), dt);
                let n = world
                    .projectiles
                    .iter()
                    .filter(|pr| pr.alive && matches!(pr.kind, ProjectileKind::Rolling { .. }))
                    .count();
                seen = seen.max(n);
            }
            (hp1 - world.players[1].hp, seen)
        }

        // 有柱子：火球被挡下，柱子后面的玩家一点伤害都不该吃到。
        let (dmg_blocked, _) = fire(true);
        assert!(
            dmg_blocked <= Fix64::ZERO,
            "柱子应完全挡住滚动火球，实际后面的玩家掉了 {dmg_blocked}"
        );
        // 对照组（无柱子）：同一发火球确实能打到人，证明上面不是因为施法压根没发生。
        let (dmg_open, seen) = fire(false);
        assert!(seen >= 1, "对照组：应至少生成一个滚动火球");
        assert!(
            dmg_open > Fix64::ZERO,
            "对照组：无柱子时同一发火球应能打到后面的玩家"
        );
    }

    #[test]
    fn obstacles_never_overlap_across_seeds() {
        // 对多种种子 + 多轮布局，验证柱子数量 ≤ 5、互不重叠、不出界、不碰玩家出生环。
        for seed in [1u64, 2, 42, 99, 908660, 20260812] {
            let mut w = World::new(2, seed);
            for round in 0..6 {
                if round > 0 {
                    w.reset_round();
                }
                let obs = &w.obstacles;
                assert!(obs.len() <= 5, "柱子数量应 ≤ 5，实际 {}", obs.len());
                for i in 0..obs.len() {
                    let a = &obs[i];
                    let d = a.pos.length().to_num::<f64>();
                    // 不出界（含半径仍远离边缘）
                    assert!(d + a.radius.to_num::<f64>() < w.arena_radius.to_num::<f64>() - 0.5,
                        "柱子应远离边缘 seed={seed} round={round} idx={i}");
                    // 不碰玩家出生环（玩家在 0.6*arena）
                    assert!(d < w.arena_radius.to_num::<f64>() * 0.6 - a.radius.to_num::<f64>() - 0.3,
                        "柱子不应碰玩家出生环 seed={seed} round={round} idx={i}");
                    for j in i + 1..obs.len() {
                        let b = &obs[j];
                        let dist = (a.pos - b.pos).length().to_num::<f64>();
                        assert!(dist >= a.radius.to_num::<f64>() + b.radius.to_num::<f64>() + 0.3,
                            "柱子不应重叠 seed={seed} round={round} {i}-{j} dist={dist}");
                    }
                }
            }
        }
    }

    #[test]
    fn obstacle_count_varies_including_zero() {
        // 柱子数量每轮随机、可为 0（无柱子）；统计多种 seed 应出现不同数量且包含 0。
        let mut counts: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for seed in 0..60u64 {
            let mut w = World::new(2, seed);
            counts.insert(w.obstacles.len());
            w.reset_round();
            counts.insert(w.obstacles.len());
        }
        assert!(counts.contains(&0), "柱子数量应包含 0（无柱子）");
        assert!(counts.len() >= 2, "柱子数量应出现多种取值，实际 {counts:?}");
        for c in &counts {
            assert!(*c <= 5, "柱子数量应 ≤ 5，实际 {c}");
        }
    }

    #[test]
    fn obstacles_change_across_rounds() {
        // 每轮 reset 用递增 round_seed，配置（数量/位置）随之变化；统计验证“不总是相同”。
        let mut configs: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut w = World::new(2, 20260812);
        for _ in 0..8 {
            configs.insert(format!("{:?}", w.obstacles));
            w.reset_round();
        }
        assert!(
            configs.len() >= 2,
            "8 轮内柱子配置应出现变化，实际 {} 种",
            configs.len()
        );
    }

    #[test]
    fn players_spawn_uniformly_on_ring() {
        // 玩家应在 0.6*arena 的环上均匀等分、互不重叠（含随机整体旋转后仍均匀）。
        for seed in [1u64, 7, 42, 908660] {
            for n in 2u32..=6 {
                let w = World::new(n, seed);
                assert_eq!(w.players.len(), n as usize);
                for i in 0..n as usize {
                    for j in i + 1..n as usize {
                        let d = (w.players[i].pos - w.players[j].pos).length().to_num::<f64>();
                        assert!(d >= 2.0, "玩家应均匀分布且不重叠 n={n} {i}-{j} dist={d}");
                    }
                }
            }
        }
    }

    #[test]
    fn reset_round_clears_projectiles_and_move_targets() {
        // 新轮不应残留上轮的飞行物与移动目标（上一轮的移动指令/子弹不能带到下一轮）。
        let mut w = World::new(2, 7);
        w.players[0].move_target = Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO));
        w.projectiles.push(Projectile {
            owner: 0,
            pos: Vec2::ZERO,
            alive: true,
            kind: ProjectileKind::Bullet {
                dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                speed: Fix64::ONE,
                damage: Fix64::ONE,
                radius: Fix64::from_num(0.2),
                remaining: Fix64::ONE,
            },
        });
        // 再补一个“延时区域”类飞行物（如星域/束缚线），验证也一并清掉。
        w.projectiles.push(Projectile {
            owner: 0,
            pos: Vec2::ZERO,
            alive: true,
            kind: ProjectileKind::Star {
                owner: 0,
                radius: Fix64::from_num(2.0),
                damage_per_sec: Fix64::ONE,
                heal_per_sec: Fix64::ZERO,
                remaining: Fix64::from_num(3.0),
                heal_team: false,
            },
        });
        w.reset_round();
        assert_eq!(w.projectiles.len(), 0, "新轮不应残留上轮的飞行物/延时区域");
        assert!(w.players[0].move_target.is_none(), "新轮不应残留上轮的移动目标");
    }

    #[test]
    fn reset_round_respawns_players_on_spawn_ring() {
        // 每轮结束玩家应重生回出生环（0.6*arena），而非留在上轮位置。
        let mut w = World::new(3, 42);
        w.players[0].pos = Vec2::ZERO;
        w.players[1].pos = Vec2::new(Fix64::from_num(100.0), Fix64::from_num(100.0));
        w.players[2].pos = Vec2::new(Fix64::from_num(-50.0), Fix64::ZERO);
        w.reset_round();
        let expected_r = w.arena_radius * Fix64::from_num(0.6);
        for (i, p) in w.players.iter().enumerate() {
            let d = p.pos.length();
            assert!(
                (d - expected_r).abs() < Fix64::from_num(0.01),
                "玩家应重生在 0.6 出生环 idx={i} d={d:?}"
            );
        }
        // 出生环上玩家应等分、互不重叠。
        for i in 0..w.players.len() {
            for j in i + 1..w.players.len() {
                let d = (w.players[i].pos - w.players[j].pos).length();
                assert!(d > Fix64::ONE, "出生环上玩家应等分不重叠 {i}-{j}");
            }
        }
    }

    #[test]
    fn obstacle_pushes_player_out() {
        let mut world = World::new(1, 50);
        world.obstacles.clear();
        world.players[0].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO);
        // 在 (0,0) 放一根半径 2 的柱子，玩家在 (2,0) 会与柱子重叠
        world.obstacles.push(Obstacle::new(Vec2::ZERO, 2.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(vec![PlayerInput::default()], dt);
        // 玩家半径 1 + 柱子半径 2 = 3；重叠应从 (2,0) 被推到 >= (3,0)
        assert!(
            world.players[0].pos.x >= Fix64::from_num(2.99),
            "玩家应从柱子里被推出，pos = {:?}",
            world.players[0].pos
        );
    }

    #[test]
    fn blink2_second_stage_is_free_short_blink() {
        let mut world = World::new(1, 51);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        let far = Vec2::new(d60(100.0), Fix64::ZERO);
        let cast = |skill: SkillId, t: Vec2| vec![PlayerInput { cast: Some((skill, Some(t))), ..Default::default() }];
        // 第一段：普通闪烁到 max_distance(5)
        world.step(cast(SkillId::Blink2, far), dt);
        let none = vec![PlayerInput::default()];
        // 等前摇(0)+后摇完成，令窗口仍活着
        for _ in 0..20 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].blink2_window.is_some(), "第一段后应开启二段窗口");
        let x1 = world.players[0].pos.x.to_num::<f64>();
        assert!(x1 > 4.9 * 60.0, "第一段应闪 ~5，实际 {}", x1);
        // 第二段：窗口内再施放 = 免冷却短闪 4
        let x_before = world.players[0].pos.x;
        world.step(cast(SkillId::Blink2, far), dt);
        let dx = (world.players[0].pos.x - x_before).to_num::<f64>();
        assert!(dx > 3.9 * 60.0 && dx < 4.1 * 60.0, "第二段应短闪 ~4，实际 {}", dx);
        assert!(world.players[0].blink2_window.is_none(), "第二段后窗口应清空");
    }

    #[test]
    fn dashslash_moves_invisibly_and_stops_on_new_target() {
        let mut world = World::new(1, 52);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        let far = Vec2::new(d60(100.0), Fix64::ZERO);
        // 施放冲刺斩朝 (100,0)
        world.step(vec![PlayerInput { cast: Some((SkillId::DashSlash, Some(far))), ..Default::default() }], dt);
        let none = vec![PlayerInput::default()];
        // 冲刺斩有 windup 0.1s：跑几帧让施法完成并进入冲刺
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        // 冲刺中：应处于隐身且持续位移
        assert!(world.players[0].dash_active, "冲刺斩应激活");
        assert!(world.players[0].stealth(), "冲刺斩应全程隐身");
        let x0 = world.players[0].pos.x;
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].pos.x > x0, "冲刺应持续前进");
        // 给出新的移动命令 → 解除冲刺 + 现身
        world.step(vec![PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(30.0), Fix64::from_num(30.0))), ..Default::default() }], dt);
        assert!(!world.players[0].dash_active, "新移动命令应解除冲刺");
        assert!(!world.players[0].stealth(), "解除冲刺应现身");
    }

    #[test]
    fn blinktowall_lands_in_front_of_obstacle() {
        let mut world = World::new(1, 53);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.obstacles.clear();
        world.players[0].pos = Vec2::ZERO;
        // 在正前方 (10,0) 放一根半径 1 的柱子
        world.obstacles.push(Obstacle::new(Vec2::new(d60(10.0), Fix64::ZERO), 1.0 * 16.0));
        // 朝 (30,0) 闪到墙：射线应命中柱子，落在柱子前（比 10 更近）
        world.step(vec![PlayerInput { cast: Some((SkillId::BlinkToWall, Some(Vec2::new(d60(30.0), Fix64::ZERO)))), ..Default::default() }], dt);
        let x = world.players[0].pos.x.to_num::<f64>();
        assert!(x > 1.0 * 60.0 && x < 9.9 * 60.0, "闪到墙应落在障碍前（<10），实际 {}", x);

        // 无障碍方向：闪 max_distance(6)
        let mut world2 = World::new(1, 54);
        world2.obstacles.clear();
        world2.players[0].pos = Vec2::ZERO;
        world2.step(vec![PlayerInput { cast: Some((SkillId::BlinkToWall, Some(Vec2::new(d60(30.0), Fix64::ZERO)))), ..Default::default() }], dt);
        let x2 = world2.players[0].pos.x.to_num::<f64>();
        assert!(x2 > 5.9 * 60.0 && x2 < 6.1 * 60.0, "无障碍应闪 max_distance(6)，实际 {}", x2);
    }

    #[test]
    fn boomerang_fireball_spawns_and_returns() {
        let mut world = World::new(2, 60);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(Fix64::from_num(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::D2Fireball, Some(Vec2::new(Fix64::from_num(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        // 回旋镖应命中挡路的敌人并造成伤害+击退
        for _ in 0..60 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "回旋镖命中敌人应造成伤害");
    }

    #[test]
    fn banana_curve_shots_hit_enemy() {
        let mut world = World::new(2, 61);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(Fix64::from_num(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::D4Fireball, Some(Vec2::new(Fix64::from_num(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        for _ in 0..80 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "香蕉弹命中敌人应造成伤害");
    }

    #[test]
    fn tleech_chains_and_heals() {
        let mut world = World::new(3, 70);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].hp = Fix64::from_num(50.0); // 施法者先残血以观察回血
        for i in 1..3 {
            world.players[i].pos = Vec2::new(Fix64::from_num(3.0 + i as f64), Fix64::ZERO);
        }
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::TLeech, Some(Vec2::new(Fix64::from_num(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ];
        for _ in 0..90 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "吸血链镖应命中敌人1");
        assert!(world.players[2].hp < hp2, "吸血链镖应链到敌人2");
        assert!(world.players[0].hp > hp0, "吸血链镖应给施法者回血");
    }

    /// 回归：转镖（TestLeech）先沿目标方向直线飞 turn_delay 后再转向最近敌人，
    /// 而不是全程自动追踪——否则会失去“飞镖先直飞再拐”的手感。
    #[test]
    fn turn_leech_turns_to_hit_side_enemy() {
        let mut world = World::new(2, 71);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].hp = Fix64::from_num(50.0); // 残血以便观察回血
        // 敌人放在侧上方（不在施法方向 (1,0) 的正前方）：只有镖转向后才能命中。
        world.players[1].pos = Vec2::new(Fix64::from_num(2.0), Fix64::from_num(2.0));
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::TestLeech, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        for _ in 0..120 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "转镖应转向命中侧面敌人（先直线后转向）");
        assert!(world.players[0].hp > hp0, "转镖命中应给施法者吸血回血");
    }

    /// 回归：吸血/跳弹镖必须**有限**（不再无限往返、也不无限重置生存时间而“永远存在”）。
    /// 修前：ratio_decay=0 + 每次命中重置 life=1.5 + 只排除上一目标 → 会在末两个敌人间无限往返；
    /// 修后：max_chain 硬上限 → 链跳 N 次后必然消失。
    #[test]
    fn chain_leech_terminates_not_infinite() {
        let mut world = World::new(5, 82);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 4 个敌人围一圈，保证“永远有最近的下一目标”，专门暴露无限往返。
        for i in 1..5 {
            world.players[i].pos = Vec2::new(Fix64::from_num(1.0 + i as f64), Fix64::ZERO);
        }
        let input = vec![
            PlayerInput { cast: Some((SkillId::TLeech, Some(Vec2::new(Fix64::from_num(2.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
            PlayerInput::default(),
            PlayerInput::default(),
        ];
        // 长时间运行（远超单镖正常生存 1.5s）。修前会因无限往返而链镖一直存活；修后应早已消失。
        for _ in 0..300 {
            world.step(input.clone(), dt);
            if world.projectiles.is_empty() {
                break;
            }
        }
        assert!(world.projectiles.is_empty(), "吸血链镖必须在有限次链跳后消失（修前会无限往返）");
    }

    // 属性系统测试（attributes_derive_and_apply_deterministically / attributes_reduce_damage_and_push）
    // 已随属性购买系统删除（2026-09-12，098c 无此机制）。

    // mana_drains_gates_and_regens 测试已随无蓝量系统删除（PORT_098B_DECISIONS.md D3）。

    // ===== 098b 名册行为测试（M1：S000/S003/S004；数值对账见 skill.rs tests） =====

    /// S000 火球：直飞命中 → FI 伤害（gx=7@L1）+ KI 击退（DAMAGE_BASE×gx×JI 封顶 2000）
    /// + 命中处生成 2.5s 点燃 DoT 场（Star 复用）。
    #[test]
    fn s000_fireball_hits_damages_knocks_and_ignites() {
        let mut world = World::new(2, 950);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 300 距离，飞行 ~0.3s
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        world.step(input.clone(), dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut ignited = false;
        for _ in 0..60 {
            // 1s 内必命中（射程 1000、目标静止）
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|pr| matches!(pr.kind, ProjectileKind::Star { .. })) {
                ignited = true;
            }
        }
        assert!(world.players[1].hp < hp1, "火球 FI 伤害应生效（L1 gx=7），hp {} -> {}", hp1, world.players[1].hp);
        assert!(
            hp1 - world.players[1].hp >= Fix64::from_num(6.5),
            "直伤约 gx=7（差额由 60 帧回血抵消），实际掉血 {:?}",
            hp1 - world.players[1].hp
        );
        // KI 击退：命中方向 +x，初速 2000（封顶）×0.35s → 位移显著 >100
        assert!(
            world.players[1].pos.x > d60(5.0) + Fix64::from_num(100.0),
            "火球应把敌人朝弹向击退，实际 x={:?}",
            world.players[1].pos.x
        );
        // 098c 实证：**无杖火球不点燃**（燃烧是火焰法杖专属；`ib` 里只有 `mI`）。
        assert!(!ignited, "无杖火球不应生成点燃 DoT 场");
    }

    /// S003 追踪弹：伤害**随飞行时间增长**（098c `kb` 10941）——基础 = gx（6+L），
    /// 飞行 2.25s 后开始加伤，到寿前最多 +2.5。
    #[test]
    fn s003_damage_grows_with_flight_time() {
        let base = Fix64::from_num(7.0); // L1 = 6+1
        let life = Fix64::from_num(4.5); // 4.5*(1+.15ei)，ei=0
        // 刚射出（剩余 = 总寿命）→ 基础伤害
        assert!(near(homing_missile_damage(base, life, life), 7.0, 1e-6));
        // 飞了 2.25s（剩余 = 总寿命-2.25）→ 刚好开始加伤（加 0）
        let at = life - Fix64::from_num(2.25);
        assert!(near(homing_missile_damage(base, life, at), 7.0, 1e-6));
        // 到寿（剩余 0）→ 7 + 2.5*(4.5-2.25)/2.25 = 7 + 2.5 = 9.5
        assert!(near(
            homing_missile_damage(base, life, Fix64::ZERO),
            9.5,
            1e-6
        ));
    }

    /// S003 追踪弹：`Nv`/`bv` 均为 true → **能撞施法者自己**；自撞触发 098c “Burn out”：
    /// 施法者移速 +100（4s），且速度 ×0.2（`set Q[Vr]=.2*Q[Vr]`），并且**不自伤**。
    #[test]
    fn s003_hitting_own_caster_burns_out() {
        let mut world = World::new(3, 1151);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO); // 远处目标（作为锁定对象）
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(Fix64::ZERO, d60(40.0));
        world.players[2].move_target = None;
        let hp0 = world.players[0].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S003, Some(Vec2::new(d60(40.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        // 等弹体飞出去（保证已过 2.25s 阈值之外的稳定性），然后把施法者“送”到弹上模拟绕回自撞
        let mut hit_self = false;
        for _ in 0..80 {
            world.step(none.clone(), dt);
            if let Some(pr) = world.projectiles.iter().find(|p| matches!(p.kind, ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Homing, .. })) {
                world.players[0].pos = pr.pos;
            }
            if world.players[0].has_buff(BuffKind::SpeedSteal(0.0)) {
                hit_self = true;
                break;
            }
        }
        assert!(hit_self, "追踪弹应能撞到施法者自己并触发 Burn out（+100 移速 buff）");
        assert_eq!(world.players[0].hp, hp0, "自撞不应自伤");
    }

    #[test]
    fn own_homing_projectile_extinguishes_dash_contact_hit() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = World::new(2, 1151);
        world.obstacles.clear();
        world.ice.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        let enemy_pos = Vec2::new(d60(40.0), Fix64::ZERO);
        world.players[1].pos = enemy_pos;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S003, Some(enemy_pos))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            if !world.projectiles.is_empty() && !world.players[0].caster.is_busy() {
                break;
            }
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(-enemy_pos))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(world.players[0].burning && world.players[0].kick.is_some());
        let dash_velocity = world.players[0].control.as_ref().unwrap().vel;
        world.players[0].pos = world.projectiles[0].pos;
        world.step(vec![PlayerInput::default(); 2], dt);

        let player = &world.players[0];
        assert!(player.has_buff(BuffKind::SpeedSteal(0.0)), "the homing projectile must hit its caster");
        assert!(!player.burning && player.kick.is_none());
        assert_eq!(player.control.as_ref().map(|control| control.vel), Some(dash_velocity * Fix64::from_num(0.2)));
    }

    /// S003 追踪弹：命中**队友（同队异主）**——098c `lb` 的 `Vv==Vv`（自）与 `cn!=cn`（敌）两分支都不入
    /// ⇒ **无伤害、无增益、且不销毁**（穿过队友，继续飞向目标）。
    #[test]
    fn s003_teammate_hit_is_transparent() {
        let mut world = World::new(3, 1152);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 0; // 队友挡在弹道上
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(d60(10.0), Fix64::ZERO); // 锁定目标（队友后面）
        world.players[2].move_target = None;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S003, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(
            !world.players[1].has_buff(BuffKind::SpeedSteal(0.0)),
            "命中队友不应给移速（098c `lb` 队友分支无效果）"
        );
        assert_eq!(world.players[1].hp, hp1, "命中队友不应造成伤害");
        assert!(world.players[2].hp < hp2, "应穿过队友、继续命中后面的敌人");
    }

    /// S003 追踪弹：锁定点击处最近敌人全速直追——目标横移也能转向命中。
    #[test]
    fn s003_homing_missile_tracks_moving_target() {
        let mut world = World::new(2, 951);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人在右上，且持续向 +y 跑（横移考验追踪转向）
        world.players[1].pos = Vec2::new(d60(4.0), d60(2.0));
        world.players[1].move_target = Some(Vec2::new(d60(4.0), d60(10.0)));
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::S003, Some(Vec2::new(d60(4.0), d60(2.0))))), ..Default::default() },
            PlayerInput::default(),
        ];
        world.step(input.clone(), dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut guard = 0;
        while world.players[1].hp >= hp1 && guard < 300 {
            world.step(none.clone(), dt); // life 4.5s=270 帧，5s 内应命中
            guard += 1;
        }
        assert!(world.players[1].hp < hp1, "追踪弹（900/s）应追上移速 210 的目标并造成伤害");
    }

    /// S003 追踪弹继承施法者**前向**速度（098c `Pb` 11285：`bO(Nb, 900*.03 + Qb, …)`，
    /// `Qb = max(0, (Q,S)·dir)`）——施法者前冲时弹速 = 900 + 前向速度。
    #[test]
    fn s003_inherits_caster_forward_speed() {
        let mut world = World::new(2, 1302);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(20.0), Fix64::ZERO);
        world.players[1].move_target = None;
        // 施法者以 210/s 向 +x 前冲（直接注入当前速度）。
        world.players[0].cur_vel = Vec2::new(Fix64::from_num(210.0), Fix64::ZERO);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S003, Some(Vec2::new(d60(20.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let speed = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Homing, speed, .. } => {
                    Some(speed.to_num::<f64>())
                }
                _ => None,
            })
            .expect("应生成 S003 追踪弹");
        assert!(speed > 900.0, "应继承前向速度（应为 900+前向），实际 {speed}");
    }

    /// S004 回旋镖：出程后回程拉回施法者，回到附近即收回消失。
    /// 098c 弧线回旋镖（Ub，D9 技能手感批）：命中后不消失——反向飞回施法者再消失。
    #[test]
    fn s004_boomerang_hits_then_returns_to_caster() {
        let mut world = World::new(2, 952);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO); // 180 处的敌人（< 800 射程）
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S004, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 098c 实码（`Sb` → `sb` → `Tb`）：**命中敌人即结算** `6.4+0.8×等级`（L1=7.2），
        // 随后弹开并转入「飞回施法者」；距施法者 <75 销毁；**没有回程 AOE**。
        // 证据：`Ub` 的 `hv[Nb]=Ni=Condition(Sb)`，`Sb` 里 `mI(nr,Vr,6.4+.8*Xv[nr],…)`；
        // tooltip「which will return to its caster … 7.2」只是旁证。
        let mut boom_seen = false;
        let mut hit_state: Option<(Vec2, Vec2, bool)> = None; // (命中瞬间位置, 速度, 是否 Home)
        let mut boom_gone = false;
        for _ in 0..300 {
            world.step(none.clone(), dt);
            let boom = world.projectiles.iter().find(|pr| {
                matches!(pr.kind, ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Boomerang, .. })
            });
            match boom {
                Some(pr) => {
                    boom_seen = true;
                    if world.players[1].hp < hp1 && hit_state.is_none() {
                        if let ProjectileKind::W098b { vel, bob_phase, .. } = &pr.kind {
                            hit_state = Some((pr.pos, *vel, *bob_phase == BoomerangPhase::Home));
                        }
                    }
                }
                None => {
                    if boom_seen {
                        boom_gone = true;
                        break;
                    }
                }
            }
        }
        assert!(boom_seen, "回旋镖应当飞出去（至少一帧存在）");
        let (pos, vel, is_home) = hit_state.expect("回旋镖应命中敌人");
        assert!(is_home, "命中后应立即转入 Home（098c `Sb` 末尾 `call sb()` → `jv=Tb`）");
        // 098c `Sb` 的弹开几何：位置 = 目标 − (Rv[镖]+Rv[目标]+10)×dir（**目标朝施法者一侧**、
        // 刚好脱出碰撞半径），速度 = −tb/100×dir（**远离目标**、即朝施法者）→ 顺势飞回家。
        let me_pos = world.players[0].pos;
        let victim_pos = world.players[1].pos;
        let d_me = (pos - me_pos).length();
        let d_victim = (victim_pos - me_pos).length();
        assert!(
            d_me < d_victim,
            "命中后弹体应被弹到「施法者与目标之间」：d_me={d_me} 应 < d_victim={d_victim}"
        );
        assert!(
            vel.dot(me_pos - pos) > Fix64::ZERO,
            "弹开后速度应指向施法者（远离目标），实际 vel={vel:?}"
        );
        assert!(boom_gone, "最终应飞回施法者附近（<75）销毁");
        let lost = (hp1 - world.players[1].hp).to_num::<f64>();
        assert!(
            (6.0..=9.0).contains(&lost),
            "单次命中伤害约 7.2（L1，含回复前），实际总掉血 {lost:.1}"
        );
    }

    /// S004 回旋镖**撞柱**（098c 两件事同时发生）：
    /// 1) 柱子的 `hv=IN`→`WA()`（8980）：推出柱面 + **沿接触法线的弹性反射** `v' = v − (1+xv)(v·n)n`（xv=1）；
    /// 2) 回旋镖的 `hv=Sb`（11342）末尾 `call sb()`（11326）：`U=w=0`、`jv=Tb`、`ev=0` → **立即转入 Home 回程**。
    /// 撞柱**不造成伤害**（`Sb` 只在 `nv[Vr]==1` 分支结算）。
    #[test]
    fn s004_boomerang_bounces_off_pillar_then_returns_home() {
        let mut world = World::new(2, 995);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(30.0), Fix64::ZERO); // 敌人放远，避开
        world.players[1].move_target = None;
        let pillar = Vec2::new(d60(5.0), Fix64::ZERO); // 300 处的柱子（半径 40）
        world.obstacles.push(Obstacle { id: 0, pos: pillar, radius: Fix64::from_num(40.0), hp: 400 });
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S004, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut after: Option<(Vec2, Vec2, Fix64)> = None; // (撞前速度, 撞后速度, 距柱心)
        for _ in 0..240 {
            let before = world
                .projectiles
                .iter()
                .find(|pr| matches!(pr.kind, ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Boomerang, .. }))
                .and_then(|pr| match &pr.kind {
                    ProjectileKind::W098b { vel, .. } => Some(*vel),
                    _ => None,
                });
            world.step(none.clone(), dt);
            let mut hit = None;
            for pr in world.projectiles.iter() {
                if let ProjectileKind::W098b { vel, bob_phase, .. } = &pr.kind {
                    if *bob_phase == BoomerangPhase::Home {
                        hit = Some((before.unwrap_or(*vel), *vel, (pr.pos - pillar).length()));
                    }
                }
            }
            if let Some(h) = hit {
                after = Some(h);
                break;
            }
        }
        let (v0, v1, d) = after.expect("回旋镖应撞上柱子");
        let f = |v: Vec2| (v.x.to_num::<f64>(), v.y.to_num::<f64>());
        let (x0, y0) = f(v0);
        let (x1, y1) = f(v1);
        assert!(x0 > 100.0, "撞前应朝 +x 飞出：{v0:?}");
        assert!(x1 < 0.0, "柱面法线≈−x → 沿法线的弹性反射应把 vx 翻为负：{v1:?}");
        let s0 = (x0 * x0 + y0 * y0).sqrt();
        let s1 = (x1 * x1 + y1 * y1).sqrt();
        // 满反弹（xv=1）速率不变；容差含「本帧前向减速度」≈1875/s²×dt ≈ 31
        assert!((s0 - s1).abs() < s0 * 0.08 + 40.0, "xv=1 → 满反弹（速率基本不变）：{s0:.1} → {s1:.1}");
        assert!(d >= Fix64::from_num(77.0), "应被推出柱面（半径 38+40）：{d}");
        assert_eq!(world.obstacles[0].hp, 400, "回旋镖撞柱不应造成柱子伤害（098c `Sb`）");
    }

    /// 098c `Sb`：S004 回旋镖 `xi>0` 时命中点 AoE（半径 `160(1+.12xi)`、伤害=直伤 `gx`、kb `.475`），
    /// 排除直击者（`Iv`）。§21.2⑤
    #[test]
    fn s004_xi_hit_aoe_splashes_bystander() {
        let run = |xi: u8| -> f64 {
            let mut world = World::new(3, 0x4001);
            world.obstacles.clear();
            world.sandbox = true;
            world.base_regen = 0.0;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[0].mastery[1] = xi;
            world.players[0].skill_levels[SkillId::S004.as_u32() as usize] = 1;
            world.players[1].team = 1;
            world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 直击
            world.players[1].move_target = None;
            world.players[2].team = 1;
            world.players[2].pos = Vec2::new(d60(5.0), d60(1.5)); // 旁观者：距命中点 90 < 半径 198
            world.players[2].move_target = None;
            let hp2 = world.players[2].hp;
            world.step(
                vec![
                    PlayerInput { cast: Some((SkillId::S004, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                    PlayerInput::default(),
                    PlayerInput::default(),
                ],
                dt,
            );
            let none = vec![PlayerInput::default(); 3];
            for _ in 0..120 {
                world.step(none.clone(), dt);
            }
            (hp2 - world.players[2].hp).to_num::<f64>()
        };
        let d_xi = run(2);
        let d_plain = run(0);
        assert!(d_xi > 1.0, "xi=2 时应 AoE 波及旁观者，实际 {d_xi}");
        assert!(d_plain < d_xi * 0.5, "xi=0 时不应有此 AoE（旁及应远小于有 xi）：plain={d_plain} xi={d_xi}");
    }

    /// S013A 移形换位：**可与柱子互换位置**（098c `MB`/`LB`：`if nv[Vr]==3 then SetUnitX/Y(...)`）。
    #[test]
    fn s013a_swaps_with_pillar() {
        let mut world = World::new(2, 4242);
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.obstacles.clear();
        world.obstacles.push(Obstacle {
            id: 0,
            pos: Vec2::new(d60(4.0), Fix64::ZERO),
            radius: Fix64::from_num(40.0),
            hp: 400,
        });
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO); // 敌人放远，避免先命中人
        world.players[1].move_target = None;
        world.players[0].skill_levels[SkillId::S013.as_u32() as usize] = 1;
        // 098c Stop 只清移动指令；换位后自定义 Q/S/U/w 继续。用长时 control 验证不被清。
        world.players[0].control = Some(crate::player::Control {
            vel: Vec2::ZERO,
            remaining: Fix64::from_num(5.0),
            decay: false,
        });
        let caster_start = world.players[0].pos;
        let pillar_start = world.obstacles[0].pos;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S013, Some(pillar_start))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..180 {
            world.step(none.clone(), dt);
        }
        let d_to_pillar_old = (world.players[0].pos - pillar_start).length();
        let d_pillar_to_caster_old = (world.obstacles[0].pos - caster_start).length();
        assert!(
            d_to_pillar_old < Fix64::from_num(90.0),
            "施法者应被换到柱子处，实际距离 {d_to_pillar_old}"
        );
        assert!(
            d_pillar_to_caster_old < Fix64::from_num(90.0),
            "柱子应被搬到施法者原位，实际距离 {d_pillar_to_caster_old}"
        );
        assert!(
            !world.projectiles.iter().any(|pr| matches!(
                pr.kind,
                ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::SwapTarget, .. }
            )),
            "交换后弹体应销毁"
        );
        assert!(world.players[0].control.is_some(), "098c Stop 不应清除冲刺/硬推 control");
    }

    /// S013A 换位（098c `KB`，`Gv=si`）：**没命中任何东西**时施法者瞬移到落点
    ///（`set K[cb]=K[nr]`，非互换）。§21.1④
    #[test]
    fn s013a_teleports_to_landing_point_when_no_hit() {
        let mut world = World::new(2, 0x1302);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(Fix64::ZERO, d60(30.0)); // 远离弹道，避免命中
        world.players[1].move_target = None;
        world.players[0].skill_levels[SkillId::S013.as_u32() as usize] = 1;
        let start = world.players[0].pos;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S013, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..90 {
            world.step(none.clone(), dt);
        }
        let moved = (world.players[0].pos - start).length().to_num::<f64>();
        assert!(moved > 250.0, "无命中时 S013A 应瞬移到落点(~300)，实际位移 {moved}");
        // 098c `ev = 点击/1700 + .03` ⇒ 落点 ≈ 300 + 0.03×1700 ≈ 351。
        let d = world.players[0].pos.length().to_num::<f64>();
        assert!((250.0..=420.0).contains(&d), "应落在点击点附近(~350)，实际 {d}");
    }

    /// 弹体互撞（098c `Av`→ 简化互毁）：两队火球对飞应互毁、不伤及玩家。
    #[test]
    fn opposing_missiles_collide_and_destroy_each_other() {
        let mut world = World::new(2, 1201);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        let p0 = Vec2::new(d60(-3.0), Fix64::ZERO);
        let p1 = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].pos = p0;
        world.players[1].pos = p1;
        world.players[0].move_target = None;
        world.players[1].move_target = None;
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S000, Some(p1))), ..Default::default() },
                PlayerInput { cast: Some((SkillId::S000, Some(p0))), ..Default::default() },
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.players[0].hp, hp0, "对撞火球不应伤及施法者 0");
        assert_eq!(world.players[1].hp, hp1, "对撞火球不应伤及施法者 1");
        assert!(
            !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })),
            "对撞后应无火球残留"
        );
    }

    /// S008 陨石（098c `iB`/`oB`）：**无飞行弹体**，落点 1.35s 后定时爆炸；自身/同队免疫。
    #[test]
    fn s008_meteor_target_is_clamped_to_1200() {
        let mut world = World::new(2, 967);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(d60(30.0), Fix64::ZERO);
        let far = Vec2::new(d60(50.0), Fix64::ZERO);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S008, Some(far))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let pos = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::DelayedBlast { .. } => Some(p.pos),
                _ => None,
            })
            .expect("meteor should spawn a DelayedBlast");
        assert!(
            (pos.x.to_num::<f64>() - 1200.0).abs() < 1.0,
            "meteor landing must clamp to 1200, got {}",
            pos.x.to_num::<f64>()
        );
    }

    #[test]
    fn s008_meteor_is_delayed_blast_and_self_immune() {
        let mut world = World::new(2, 966);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人站在落点附近（±18 内，位于衰减范围内，且在场内避免熔浆伤害）。
        let landing = Vec2::new(d60(6.0), Fix64::ZERO);
        world.players[1].pos = landing + Vec2::new(d60(0.3), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1_before = world.players[1].hp;
        let hp0_before = world.players[0].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S008, Some(landing))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        // 落地前：场上应是 DelayedBlast（落点），而不是任何飞行弹体。
        assert!(
            world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::DelayedBlast { .. })),
            "陨石应在落点生成 DelayedBlast"
        );
        assert!(
            !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })),
            "陨石不应有飞行弹体"
        );
        // 落地前不结算。
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.players[1].hp, hp1_before, "1.0s 时还没到 1.35s，不应结算");
        // 到点：敌人受中心附近伤害（≈14）、施法者自身不受伤害、不卐 Scorched。
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[1].hp < hp1_before,
            "到点应对范围内敌人造成伤害（{} -> {}）",
            hp1_before.to_num::<f64>(),
            world.players[1].hp.to_num::<f64>()
        );
        assert_eq!(world.players[0].hp, hp0_before, "陨石不应伤及施法者本人（同队免疫）");
        assert!(!world.players[1].has_buff(BuffKind::Scorched), "098c 陨石不施加灼烧");
    }

    /// M3 2c：死亡面具吸血——攻方按伤害 24% 回血；火球法杖改写火球直伤 5.5+0.5L。
    #[test]
    fn item_combat_hooks_lifesteal_and_firestaff() {
        // 吸血：玩家1 持面具，闪电打玩家0 → 回血 24%×10=2.4
        let mut world = World::new(2, 969);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(50.0);
        world.players[1].set_items(&[crate::item::ItemId::FireMask]);
        world.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::TestLightning, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..20 {
            if world.players[1].hp > Fix64::from_num(50.0) { break; }
            world.step(none.clone(), dt);
        }
        let healed = (world.players[1].hp - Fix64::from_num(50.0)).to_num::<f64>();
        assert!((healed - 2.4).abs() < 0.3, "面具应吸血 24%×10≈2.4，实际 {healed}");
        assert!(world.players[0].hp < world.players[0].max_hp, "目标应受伤");
    }

    /// 098c `LC`：持火法杖（`I00D`）施放 nova（S001/S020/S021）→ 开「7251 窗口」`4*jn` 秒；无杖不开。
    #[test]
    fn firestaff_window_opens_on_nova_cast() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 持杖：开窗口
        let mut world = World::new(2, 1301);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].set_items(&[crate::item::ItemId::FireStaff]);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].has_buff(BuffKind::FireStaffWindow), "持杖施放天罚应开火法杖窗口");
        // 无杖：不开
        let mut w2 = World::new(2, 1302);
        w2.obstacles.clear();
        w2.sandbox = true;
        w2.players[0].pos = Vec2::ZERO;
        w2.players[0].move_target = None;
        w2.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            w2.step(none.clone(), dt);
        }
        assert!(!w2.players[0].has_buff(BuffKind::FireStaffWindow), "无火法杖不应开窗口");
    }

    /// 098c `Ab` 窗口分支：处于 `LC` 窗口内发射的火球走 `Eb` → 点燃总量 ×2.4、时长 `5*jn`（否则基线）。
    #[test]
    fn s000_window_doubles_ignite_param() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let spawn_and_read = |window: bool| -> (f64, f64) {
            let mut w = World::new(2, if window { 1304 } else { 1303 });
            w.obstacles.clear();
            w.players[0].pos = Vec2::ZERO;
            w.players[0].move_target = None;
            w.players[0].set_items(&[crate::item::ItemId::FireStaff]);
            if window {
                w.players[0].add_buff(BuffKind::FireStaffWindow, 4.0);
            }
            w.step(vec![
                PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            for _ in 0..20 {
                w.step(none.clone(), dt);
            }
            w.projectiles
                .iter()
                .find_map(|p| match &p.kind {
                    ProjectileKind::W098b { ignite, debuff_dur, is_fireball: true, .. } => {
                        Some((ignite.unwrap_or_default().to_num::<f64>(), debuff_dur.to_num::<f64>()))
                    }
                    _ => None,
                })
                .expect("应生成火球弹体")
        };
        let (base_ignite, base_dur) = spawn_and_read(false);
        let (win_ignite, win_dur) = spawn_and_read(true);
        assert!((base_ignite - 3.5).abs() < 1e-6, "基线点燃总量 L1=3.5，实际 {base_ignite}");
        assert!((base_dur).abs() < 1e-6, "基线火球不覆盖点燃时长（由 2.5 兜底），实际 {base_dur}");
        assert!((win_ignite - 3.5 * 2.4).abs() < 1e-6, "窗口内点燃总量 = 基线×2.4 = 8.4，实际 {win_ignite}");
        assert!((win_dur - 5.0).abs() < 1e-6, "窗口内点燃时长 5*jn=5，实际 {win_dur}");
    }

    /// 098c 天罚改件（mC 实证）：鲜血之剑 +1 伤/命中每敌回 2 血；
    /// 守护之盾 = 火球充能 → 天罚后 5s 减伤窗口（不再是无条件常驻减免）。
    #[test]
    fn smite_items_sword_and_shield() {
        let mut world = World::new(3, 970);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        // 施法者持剑（天罚伤害 10+1=11）+ 持盾
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].set_items(&[crate::item::ItemId::BloodSword1, crate::item::ItemId::GuardianShield1]);
        // p1 在 -120（火球不会碰它），p2 在 +120（充当充能靶；被击退飞出天罚半径）
        world.players[1].pos = Vec2::new(d60(-2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let (hp0, hp1) = (world.players[0].hp, world.players[1].hp);
        // 先用火球命中 p2 充能（098c：ib 命中 → Ha=true；770 初速击退把 p2 推出 250 半径）
        world.players[0].caster = crate::skill::Caster::new();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(2.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(); 3];
        for _ in 0..40 {
            world.step(none.clone(), dt); // 火球飞抵目标 → 充能
        }
        assert!(world.players[0].aegis_charged, "火球命中后守护盾应充能");
        // 天罚：p1（未被火球碰）吃 10+1=11；施法者自伤后按命中敌数回血 (Zr+1)×n。
        // 火球直伤+灼烧 tick 已让 Gn 成长若干次（D9），重置以便断言裸伤害。
        world.players[0].caster = crate::skill::Caster::new();
        world.players[0].growth = 1.0;
        world.players[0].mana = 50.0; // 已知张力起点，验证天罚的 DX 衰减（098c 非回血）
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        for f in 0..60 {
            world.step(none.clone(), dt); // windup 0.7s
            if f == 44 {
                // 天罚刚落地即采集：击退会把 p1 推出场外进岩浆（098c 正确行为）。
                // 伤害 250 内**满额**不衰减（`1-d/1000` 只作用于击退）：p1 在 120 处仍吃 10+1=11。
                let d1 = (hp1 - world.players[1].hp).to_num::<f64>();
                assert!((d1 - 11.0).abs() < 0.5, "目标应吃满额 11 天罚（不随距离衰减），实际 {d1}");
            }
        }
        assert!(!world.players[0].aegis_charged, "天罚释放应消耗充能");
        // 施法者：满血 100 − 自伤 11（**无回血！** 098c `DX` 是张力−、不是回血）
        let hp0_now = world.players[0].hp.to_num::<f64>();
        assert!((hp0_now - 89.0).abs() < 0.5, "自伤 11 后不应回血（098c DX=张力），实际 {hp0_now}");
        // 张力：50 − (Zr+1)×n（Zr=1、n=1~2）
        assert!(world.players[0].mana < 50.0, "天罚命中应减少张力 (Zr+1)×n，实际 {}", world.players[0].mana);
        // 天罚后获得 5s 减伤窗口（Aegis buff）
        assert!(world.players[0].has_buff(BuffKind::Aegis), "天罚后应挂 5s 减伤窗口");
        let _ = hp0;
    }

    /// 098c `HC`：**任一 F nova（天罚/灾变/虔诚）施放即消耗守护充能**
    ///（`mC`7953 / `qC`8077 / `QC`8165 三处同构），且**不要求 nova 命中**。§22.2③
    #[test]
    fn any_f_nova_consumes_aegis_charge_without_hits() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for skill in [SkillId::S001, SkillId::S020, SkillId::S021] {
            let mut world = World::new(2, 0x8801);
            world.obstacles.clear();
            world.sandbox = true;
            world.base_regen = 0.0;
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[0].set_items(&[crate::item::ItemId::GuardianShield1]);
            // 敌人远在 250 半径外 → nova **一个都没命中**（验证“不要求命中”）。
            world.players[1].pos = Vec2::new(d60(60.0), Fix64::ZERO);
            world.players[1].move_target = None;
            world.players[0].aegis_charged = true; // 已充能（等效火球命中后）
            world.players[0].caster = crate::skill::Caster::new();
            world.step(
                vec![PlayerInput { cast: Some((skill, None)), ..Default::default() }, PlayerInput::default()],
                dt,
            );
            let none = vec![PlayerInput::default(); 2];
            for _ in 0..90 {
                world.step(none.clone(), dt);
            }
            assert!(!world.players[0].aegis_charged, "{skill:?} 施放应消耗守护充能（即使未命中）");
            assert!(world.players[0].has_buff(BuffKind::Aegis), "{skill:?} 施放后应挂 'aegs' 减伤窗口");
        }
    }

    #[test]
    #[ignore = "audit: aegis applies duration multiplier twice"]
    fn audit_aegis_duration_scales_once_with_jn() {
        let mut world = World::new(1, 0x8801);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].set_items(&[crate::item::ItemId::GuardianShield1, crate::item::ItemId::PocketWatch2]);
        world.players[0].aegis_charged = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }], dt);
        for _ in 0..120 {
            if world.players[0].has_buff(BuffKind::Aegis) { break; }
            world.step(vec![PlayerInput::default()], dt);
        }
        let remaining = world.players[0].buffs.iter().find(|b| b.kind == BuffKind::Aegis && b.remaining > Fix64::ZERO).expect("aegis active").remaining.to_num::<f64>();
        let expected = 5.0 * 1.25 - dt.to_num::<f64>();
        assert!((remaining - expected).abs() < 0.02, "AUDIT_ORIGINAL_AEGIS_DURATION: remaining={remaining}, expected≈{expected}");
    }

    /// 098c `MC`（死亡面具）：天罚期间生命偷取 `vi` **翻倍**（`vi=2*vi`→结束复原）。
    #[test]
    fn s001_death_mask_doubles_lifesteal() {
        let delta = |mask: bool| -> f64 {
            let mut world = World::new(2, 0x1001);
            world.obstacles.clear();
            world.sandbox = true;
            world.base_regen = 0.0;
            world.players[0].team = 0;
            world.players[1].team = 1;
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
            world.players[1].move_target = None;
            if mask {
                world.players[0].set_items(&[crate::item::ItemId::FireMask]);
            }
            world.players[0].caster = crate::skill::Caster::new();
            world.players[0].growth = 1.0;
            let hp0 = world.players[0].hp;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.step(
                vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }, PlayerInput::default()],
                dt,
            );
            let none = vec![PlayerInput::default(); 2];
            for _ in 0..90 {
                world.step(none.clone(), dt);
            }
            (world.players[0].hp - hp0).to_num::<f64>()
        };
        let no_mask = delta(false); // ≈ −11（仅自伤，无吸血）
        let with_mask = delta(true); // −11 + 吸血（且天罚下翻倍）
        assert!(with_mask > no_mask, "死亡面具在天罚下应带来更多吸血（HP 变化 {no_mask} vs {with_mask}）");
    }

    /// 098c 柱子可摧毁（D9 批次3）：火球命中扣 HP（nx=40），归零移除；每轮重生成。
    #[test]
    fn pillar_takes_damage_and_breaks() {
        let mut world = World::new(2, 975);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(3.0), Fix64::ZERO), 24.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        // 对柱子连发火球（每发直伤 gx≈7 → 6 发摧毁 40HP）
        let mut saw_break = false;
        for _ in 0..10 {
            if world.obstacles.is_empty() {
                break;
            }
            world.players[0].caster = crate::skill::Caster::new(); // 清 CD
            world.step(vec![
                PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            let none = vec![PlayerInput::default(), PlayerInput::default()];
            for _ in 0..40 {
                world.step(none.clone(), dt);
                if world.combat_events.iter().any(|e| matches!(e, CombatEvent::PillarBreak { .. })) {
                    saw_break = true;
                }
            }
        }
        assert!(world.obstacles.is_empty(), "柱子 HP 40 应被火球连发摧毁");
        assert!(saw_break, "柱子被摧毁应产生 PillarBreak 表现事件");
    }

    /// S000 火球**撞柱**（098c 实证）：`Ab` 生成处**没有** `set xv[Nb]=1` → 默认 `xv=-1`
    /// → 撞柱**不反弹**；火球自己的 `hv=ib`(10283) 对柱（`Dv` → `wR` 为真）结算 `mI(6.3+0.7L)`
    /// 伤柱 + `IA(nr)` 销毁（只有 S004/S014/S016 等设了 `xv=1` 的才反弹）。
    #[test]
    fn fireball_is_stopped_by_pillar_and_damages_it() {
        let mut world = World::new(2, 978);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(3.0), Fix64::ZERO), 24.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new(); // 清 CD
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut bounced = false;
        for _ in 0..60 {
            world.step(none.clone(), dt);
            for pr in world.projectiles.iter() {
                if let ProjectileKind::W098b { vel, pillar_bounce: true, .. } = pr.kind {
                    if vel.x < Fix64::ZERO {
                        bounced = true;
                    }
                }
            }
        }
        assert!(!bounced, "火球不应反弹（098c `Ab` 未设 xv）");
        assert!(
            !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })),
            "火球应被柱子挡下销毁"
        );
        assert_eq!(world.obstacles[0].hp, 40 - 7, "应对柱子造成 6.3+0.7L（L1=7）伤害，实际 HP={}", world.obstacles[0].hp);
    }

    /// S008B 岩浆撞柱：098c `VB`（`Na`）柱分支 `mI(nr,Vr,$A+2*Xv,.8)` → **固定 `10+2L`**（别于直伤 3+1.5L）。
    #[test]
    fn s008b_magma_pillar_damage_is_10_plus_2l() {
        let mut world = World::new(2, 0x8008);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(3.0), Fix64::ZERO), 24.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S008.as_u32() as usize] = true; // B=岩浆
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S008, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.obstacles[0].hp, 40 - 12, "S008B 撞柱应 10+2L=12（L1），实际 HP={}", world.obstacles[0].hp);
    }

    /// 098c 动量交换（D9 批次2）：高速玩家撞低速玩家 → 速度法向分量交换。
    #[test]
    fn collision_exchanges_momentum() {
        let mut world = World::new(2, 974);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(Fix64::from_num(80.0), Fix64::ZERO); // 接触距离 60 附近
        world.players[1].move_target = None;
        // 玩家1 冲向玩家0（高法向速度），玩家0 静止
        world.players[1].cur_vel = Vec2::new(Fix64::from_num(-400.0), Fix64::ZERO);
        for _ in 0..30 {
            let v0 = world.players[0].cur_vel.length().to_num::<f64>();
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
            if v0 == 0.0 && world.players[0].cur_vel.length() > Fix64::ZERO {
                break; // 动量已交换
            }
        }
        // 交换后玩家0 应获得 -x 方向速度（被撞飞），玩家1 减速
        let v0 = world.players[0].cur_vel.length().to_num::<f64>();
        assert!(v0 > 100.0, "动量交换后玩家0 应获得速度，实际 {v0}");
        assert!(world.players[0].pos.x < d60(5.0), "玩家0 应被撞向 -x");
    }

    /// 098c `PX→DX`：**吸血会降低施法者自身张力**（`hI` 的 `PX(HI,HX*.08*vi)` 内含 `DX(heal/2)`）。
    #[test]
    fn lifesteal_reduces_attacker_tension() {
        let mut world = World::new(2, 9730);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].set_items(&[crate::item::ItemId::FireMask]); // 24% 吸血
        world.players[0].mana = 50.0; // 已知起点
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].mana < 50.0, "吸血应降攻方张力（PX→DX），实际 {}", world.players[0].mana);
    }

    /// 098c `nA`：岩浆伤 `dX(id,To[id])` → 受岩浆伤同时**涨张力**（挨打回魔）。
    #[test]
    fn lava_damage_gains_tension() {
        let mut world = World::new(1, 9731);
        world.obstacles.clear();
        world.sandbox = false;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(world.arena_radius + Fix64::from_num(200.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[0].mana = 0.0;
        for _ in 0..60 {
            world.step(vec![PlayerInput::default()], dt);
        }
        assert!(world.players[0].mana > 0.0, "岩浆伤应涨张力，实际 {}", world.players[0].mana);
    }

    /// 098c 魔法张力（D9 批次1）：挨打回魔（受多少伤加多少魔）+ 击退随魔法放大。
    #[test]
    fn mana_tension_gain_and_knockback_scaling() {
        let mut world = World::new(2, 973);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        assert_eq!(world.players[1].mana, 0.0, "出生魔法 0");
        // 火球命中玩家1：直伤 7 → mana += 7；击退初速 = (100+7)×7×1.1 ≈ 824/s
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].mana >= 7.0, "挨打应回魔（直伤 7），实际 {}", world.players[1].mana);
        assert!(world.players[0].growth > 1.0, "命中敌人应成长 Gn×1.1，实际 {}", world.players[0].growth);
        // 施法者成长后同技能伤害放大：第二发直伤 = 7×1.1
        let hp1 = world.players[1].hp;
        world.players[0].caster = crate::skill::Caster::new(); // 清 CD
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 击退后拉回
        world.players[1].control = None;
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let total = hp1 - world.players[1].hp;
        // 第二发直伤在 Gn 成长后约为 7×1.1≈7.7（点燃等 DoT 不再随 Gn 指数上涨，见
        // `dot_damage_does_not_grow_gn_or_oneshot`）。这里只断言“第二发确实打中了且量级合理”。
        assert!(total > 7.0, "成长后第二发应仍有 ~7.7 直伤，合计 >7，实际 {total}");
    }

    /// M5 熔岩（圈外=熔岩统一，D8）：熔岩靴激活式——熔岩上用天罚 → 87.5% 窗口（1 档 3s）
    /// + CD 25s；窗口外吃全额 9/s + 惩罚。
    /// M5 熔岩靴激活式（098c I00J-L）：熔岩上用天罚 → LavaShield 87.5%×3s（1 档）+ CD25s；
    /// 窗口内熔岩伤 9×12.5%=1.125/s，窗口外恢复全额（含天罚自伤场景的复合口径，用区间断言）。
    #[test]
    fn lava_boots_resist_out_of_bounds_damage() {
        let mut world = World::new(1, 971);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.players[0].pos = Vec2::new(d60(20.5), d60(20.5)); // 场外（熔岩上）
        world.players[0].set_items(&[crate::item::ItemId::LavaBoots1]);
        world.players[0].hp = Fix64::from_num(50.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        // 站熔岩上放天罚（windup 0.7s）→ 激活 LavaShield 3s
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default()];
        for _ in 0..60 {
            if world.players[0].has_buff(BuffKind::LavaShield) {
                break;
            }
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].has_buff(BuffKind::LavaShield), "熔岩上天罚应激活抵抗窗口");
        assert!(world.players[0].lava_boot_cd > Fix64::from_num(24.0), "激活后进入 ~25s CD");
        // 窗口期 1s（含 windup 段）：总额 = 0.7s 天罚自伤段(10) + 熔岩伤 1.125 + ...
        // 复合口径复杂，用区间断言：窗口内 1s 净损应在 8~13 之间（自伤10+熔岩1.125-回血0，叠加期部分全额）
        let hp_start = world.players[0].hp.to_num::<f64>();
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let lost = hp_start - world.players[0].hp.to_num::<f64>();
        assert!(lost > 0.5 && lost < 3.0, "窗口内熔岩伤应减免至 1.125/s，1s 损 {lost}");
        // 无靴对照：单独 1s 全额 9
        let mut world2 = World::new(1, 971);
        world2.base_regen = 0.0; // 屏蔽基础回血，单独量度熔岩伤
        world2.players[0].pos = Vec2::new(d60(20.5), d60(20.5));
        world2.players[0].hp = Fix64::from_num(50.0);
        for _ in 0..60 {
            world2.step(none.clone(), dt);
        }
        let lost2 = 50.0 - world2.players[0].hp.to_num::<f64>();
        assert!((lost2 - 9.0).abs() < 0.1, "无靴 1s 应掉 9，实际 {lost2}");
    }

    /// M3 物品派生数值：靴加速度、斗篷回血、头盔 kb 取 max、坠饰加生命上限。
    #[test]
    fn item_effects_apply_to_player_stats() {
        let mut world = World::new(1, 968);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        let p = &mut world.players[0];
        p.set_items(&[
            crate::item::ItemId::Boots3,   // +40 移速
            crate::item::ItemId::Cloak3,   // +0.4 回复（098c 无移速惩罚）
            crate::item::ItemId::Helm3,    // -32% kb +20 生命 -15 移速
            crate::item::ItemId::Amulet3,  // +30 生命 +0.1 回复
        ]);
        // 移速平加：+40（靴）-15（头盔）= +25（098c 斗篷无移速惩罚）
        let expected_flat = 40.0 - 15.0;
        let expected_speed = crate::player::BASE_SPEED + expected_flat;
        let got = p.base_speed_for_test().to_num::<f64>();
        assert!((got - expected_speed).abs() < 0.01, "移速应 {expected_speed}，实际 {got}");
        // 回复：098c 基础 0.5/s + 0.4 斗篷 + 0.1 坠饰 = 1.0/s
        let regen = crate::balance::Balance::default().hp_regen + p.item_fx.regen_add - p.item_fx.regen_penalty;
        assert!((regen - 1.0).abs() < 1e-6, "回复应 0.5(基础)+0.4+0.1 = 1.0/s，实际 {regen}");
        // kb：098c 无点数属性 → 仅物品（头盔）0.32
        assert!((p.effective_kb_reduction() - 0.32).abs() < 1e-9);
        // 生命上限：基础 100 + 物品 20 + 30 = 150（refresh_derived 落账）
        p.refresh_derived();
        assert!(near(p.max_hp, 150.0, 0.01), "生命上限应 150，实际 {:?}", p.max_hp);
    }

    /// `configure_regen`：房间设置可调基础回血（098c 主机常量 `-C9`）。
    #[test]
    fn explode_multi_hit_emits_hattrick_or_vampire() {
        // 一次 AoE 命中 ≥3 敌人 → 098c 播报事件（Hattrick；戴死亡面具则 Vampire）。
        let setup = |w: &mut World| {
            w.obstacles.clear();
            w.players[0].pos = Vec2::new(Fix64::from_num(20.0), Fix64::ZERO);
            w.players[0].team = 0;
            for p in w.players.iter_mut().skip(1) {
                p.team = 1;
            }
            w.players[1].pos = Vec2::new(Fix64::from_num(1.0), Fix64::ZERO);
            w.players[2].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(1.0));
            w.players[3].pos = Vec2::new(-Fix64::from_num(1.0), Fix64::ZERO);
        };
        let mut w = World::new(4, 7);
        setup(&mut w);
        let n = w.explode_at(
            Vec2::ZERO, 0, Fix64::from_num(3.0), Fix64::from_num(5.0), Fix64::ZERO,
            true, DeniedMode::Off, DmgFalloff::None, KbAttn::Radius,
        );
        assert_eq!(n, 3, "应命中 3 个敌人");
        assert!(
            w.combat_events.iter().any(|e| matches!(e, CombatEvent::Explode { .. })),
            "AoE 爆炸应产生 Explode 表现事件"
        );
        assert!(
            w.combat_events.iter().any(|e| matches!(e, CombatEvent::MultiHit { vampire: false, .. })),
            "≥3 命中应产生 Hattrick（非吸血鬼）事件"
        );

        let mut v = World::new(4, 7);
        setup(&mut v);
        v.players[0].set_items(&[crate::item::ItemId::FireMask]);
        let _ = v.explode_at(
            Vec2::ZERO, 0, Fix64::from_num(3.0), Fix64::from_num(5.0), Fix64::ZERO,
            true, DeniedMode::Off, DmgFalloff::None, KbAttn::Radius,
        );
        assert!(
            v.combat_events.iter().any(|e| matches!(e, CombatEvent::MultiHit { vampire: true, .. })),
            "戴死亡面具应产生 Vampire 事件"
        );

        // 事件不进模拟：`step` 开头清空上一帧表现事件。
        let none = vec![PlayerInput::default(); 4];
        v.step(none, Fix64::from_num(1.0 / 60.0));
        assert!(v.combat_events.is_empty(), "step 应清空上一帧表现事件");
    }

    #[test]
    fn explosion_credits_adjusted_damage_and_skips_allies_and_direct_hit_target() {
        let mut world = World::new(4, 21);
        world.configure_mode(3);
        for player in &mut world.players {
            player.pos = Vec2::ZERO;
        }
        world.players[0].growth = 1.0;
        world.players[1].team = world.players[0].team;
        world.players[3].dmg_taken_mult = 0.5;
        world.players[3].hp = Fix64::ONE;

        let hits = world.explode_at_ex(
            Vec2::ZERO, 0, Fix64::from_num(100), Fix64::from_num(8), Fix64::ZERO,
            true, DeniedMode::Off, DmgFalloff::None, KbAttn::Fixed, Some(2),
        );

        assert_eq!(hits, 1);
        let expected = Fix64::from_num(4);
        assert_eq!(world.damage_matrix[0], [Fix64::ZERO, Fix64::ZERO, Fix64::ZERO, expected]);
        assert_eq!(world.avatar_score[0], expected);
        assert_eq!(world.players[0].growth, 1.0);
        assert_eq!(world.take_kills(), vec![(0, 3)]);
    }

    /// 接触 AoE（`bA`/`SI`）：`splash_damage` 返回命中数（供表现事件决定是否画圈）。
    #[test]
    fn splash_damage_reports_hit_count() {
        let mut w = World::new(3, 11);
        for p in w.players.iter_mut() {
            p.alive = true;
        }
        w.players[0].team = 0;
        w.players[0].pos = Vec2::ZERO;
        w.players[1].team = 1;
        w.players[1].pos = Vec2::new(Fix64::from_num(30.0), Fix64::ZERO);
        w.players[2].team = 1;
        w.players[2].pos = Vec2::new(Fix64::from_num(300.0), Fix64::ZERO); // 半径外
        let hits = splash_damage(
            &mut w.players,
            Vec2::ZERO,
            0,
            Fix64::from_num(5.0),
            Fix64::from_num(50.0),
            0.0,
            Fix64::ONE,
        );
        assert_eq!(hits, 1, "仅半径内的敌人被命中");
    }

    /// `explode_at` 的 `DmgFalloff::Mul`（陨石 `oB` 用的乘法距离衰减）：中心 > 边缘。
    /// 注意：天罚/虔诚**不用**它——它们的 `1-d/1000` 只作用于击退（见下一个测试）。
    #[test]
    fn explode_at_mul_falloff_is_distance_based() {
        let mut w = World::new(3, 5);
        for p in w.players.iter_mut() {
            p.alive = true;
        }
        w.players[0].team = 0;
        w.players[0].pos = Vec2::ZERO;
        w.players[1].team = 1;
        w.players[1].pos = Vec2::ZERO; // 中心
        w.players[2].team = 1;
        w.players[2].pos = Vec2::new(Fix64::from_num(200.0), Fix64::ZERO); // 半径内、远离中心
        let _ = w.explode_at(
            Vec2::ZERO,
            0,
            Fix64::from_num(250.0),
            Fix64::from_num(10.0),
            Fix64::ZERO,
            true,
            DeniedMode::Conditional,
            DmgFalloff::Mul(Fix64::from_num(1000.0)),
            KbAttn::Mul(Fix64::from_num(1000.0)),
        );
        let d_center = 100.0 - w.players[1].hp.to_num::<f64>();
        let d_edge = 100.0 - w.players[2].hp.to_num::<f64>();
        assert!(d_center > d_edge, "中心伤害应高于边缘: {d_center} vs {d_edge}");
        assert!((d_edge / d_center - 0.8).abs() < 0.05, "200/1000 → 边缘约 0.8×，实际 {}", d_edge / d_center);
    }

    /// S001/S021 的**击退**同样是 `lI = 1 - d/1000`（`mI(ii,gX,cX,1-cO/$3E8)`）——
    /// 不是半径衰减（`(1-d/radius)`），也不是固定系数。
    #[test]
    fn smite_knockback_uses_1_minus_d_over_1000() {
        let mut w = World::new(3, 1301);
        w.obstacles.clear();
        w.players[0].team = 0;
        w.players[0].pos = Vec2::ZERO;
        w.players[1].team = 1;
        w.players[1].pos = Vec2::new(Fix64::from_num(100.0), Fix64::ZERO);
        w.players[2].team = 1;
        w.players[2].pos = Vec2::new(Fix64::from_num(200.0), Fix64::ZERO);
        let _ = w.explode_at(
            Vec2::ZERO,
            0,
            Fix64::from_num(250.0),
            Fix64::from_num(10.0),
            Fix64::from_num(1000.0),
            true,
            DeniedMode::Conditional,
            DmgFalloff::None, // 看击退，与 S001 实际调用一致（伤害不衰减）
            KbAttn::Mul(Fix64::from_num(1000.0)),
        );
        let vel = |i: usize| w.players[i].kb_vel.length().to_num::<f64>();
        let (v1, v2) = (vel(1), vel(2));
        assert!(v1 > v2, "近处击退应更强: {v1} vs {v2}");
        // `1-d/1000`: 100→0.9、200→0.8 → 比值≈0.889；
        // 若是半径衰减 `(1-d/250)` 则比值≈(0.2/0.6)=0.333，可区分。
        let ratio = v2 / v1;
        assert!(ratio > 0.7, "应为 1-d/1000 衰减（比值≈0.89），实际 {ratio}");
    }

    #[test]
    /// 098c `Denied`（`mC`/`qC`/`QC`）：**敌人挂在自己身上**的链（`Fv[gX]==施法者`）在敌人处于特殊状态
    ///（危险地形/风步/凤凰态）时被天罚断开；S020（`qC`）**无条件**；队友挂上来的链不断；**与半径无关**。
    fn smite_denied_breaks_link_on_special_target() {
        let enemy_tether = || Projectile {
            owner: 1,
            kind: ProjectileKind::Tether {
                owner: 1,
                anchor: TetherAnchor::Player(0),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::ZERO,
                pull: TetherPull::TargetToOwner,
                remaining: Some(Fix64::from_num(1.0)),
                beam: false,
                red: false,
            },
            pos: Vec2::ZERO,
            alive: true,
        };
        let smite = |w: &mut World, denied: DeniedMode| {
            w.explode_at(
                Vec2::ZERO, 0, Fix64::from_num(50.0), Fix64::from_num(3.0), Fix64::ZERO,
                true, denied, DmgFalloff::None, KbAttn::Radius,
            )
        };
        // A) 敌人链 + 敌人风步 + S001（有条件）→ 断链 + Denied。
        let mut w = World::new(2, 4242);
        w.obstacles.clear();
        w.players[1].windwalk_state = Fix64::from_num(1.0);
        w.projectiles.push(enemy_tether());
        smite(&mut w, DeniedMode::Conditional);
        assert!(w.combat_events.iter().any(|e| matches!(e, CombatEvent::Denied { .. })), "风步+被链应 Denied");
        assert!(!w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "应断链");
        // B) 敌人链 + 敌人普通状态 + S001（有条件）→ 不断。
        let mut w = World::new(2, 4242);
        w.obstacles.clear();
        w.projectiles.push(enemy_tether());
        smite(&mut w, DeniedMode::Conditional);
        assert!(!w.combat_events.iter().any(|e| matches!(e, CombatEvent::Denied { .. })));
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })));
        // C) 敌人链 + 敌人普通状态 + S020（无条件）→ 断。
        let mut w = World::new(2, 4242);
        w.obstacles.clear();
        w.projectiles.push(enemy_tether());
        smite(&mut w, DeniedMode::Unconditional);
        assert!(w.combat_events.iter().any(|e| matches!(e, CombatEvent::Denied { .. })), "S020 应无条件 Denied");
        assert!(!w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })));
        // D) 队友链（owner 同队）+ 风步 → 不断（只断敌人）。
        let mut w = World::new(2, 4242);
        w.obstacles.clear();
        w.players[1].team = 0;
        w.players[1].windwalk_state = Fix64::from_num(1.0);
        w.projectiles.push(enemy_tether());
        smite(&mut w, DeniedMode::Conditional);
        assert!(!w.combat_events.iter().any(|e| matches!(e, CombatEvent::Denied { .. })), "队友链不应 Denied");
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })));
    }

    #[test]
    fn burnout_triggers_on_ally_contact_while_burning() {
        // 098c `lb`：燃烧冲刺（Hr）撞到**同队**单位 → Burnout（熄火 + 对队友造成伤害）。
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut w = World::new(3, 5);
        w.obstacles.clear();
        w.ice.clear();
        w.players[0].team = 0;
        w.players[1].team = 0;
        w.players[0].pos = Vec2::ZERO;
        let target = Vec2::new(Fix64::from_num(360), Fix64::ZERO);
        w.players[1].pos = -target;
        w.players[2].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(360));
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(target))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        assert!(w.players[0].burning && w.players[0].kick.is_some());

        let contact = Vec2::new(Fix64::ONE, Fix64::ZERO);
        w.players[1].pos = w.players[0].pos + contact;
        let hp1 = w.players[1].hp;
        let evs = resolve_player_collisions(&mut w.players, dt, Fix64::ONE, Fix64::ONE);
        assert!(
            evs.iter().any(|e| matches!(e, CombatEvent::Burnout { .. })),
            "同队接触应触发 Burnout 事件"
        );
        assert!(w.players[1].hp < hp1, "队友应受到 Burnout 伤害");
        assert!(!w.players[0].burning, "Burnout 应熄灭燃烧状态");
        assert!(w.players[0].control.is_none() && w.players[0].cur_vel == Vec2::ZERO);

        // An enemy walks into the extinguished caster within the old kick window.
        w.players[1].pos = -target;
        w.players[2].pos = w.players[0].pos + contact;
        let enemy_hp = w.players[2].hp;
        resolve_player_collisions(&mut w.players, dt, Fix64::ONE, Fix64::ONE);
        assert_eq!(w.players[2].hp, enemy_hp, "the spent dash cannot hit again");
    }

    #[test]
    fn windwalk_parry_refreshes_and_knocks_back() {
        // 098c `CA` 招架：风步 B（`windwalk_state>0`）+ `gr` 就绪，被敌人伤害 →
        // 刷新风步、`gr` 进入 0.5s 冷却、双方互相击退。
        let mut w = World::new(2, 42);
        w.obstacles.clear();
        w.players[0].team = 0;
        w.players[1].team = 1;
        // 风步者在原点，敌人在 +x；招架应把两者**互相推开**（敌 −x、自己 +x）。
        w.players[0].pos = Vec2::ZERO;
        w.players[1].pos = Vec2::new(Fix64::from_num(60.0), Fix64::ZERO);
        w.players[0].windwalk_state = Fix64::from_num(1.0);
        w.players[0].parry_ready = true;
        w.players[0].contact_by_enemy = Some(1);
        let before_ww = w.players[0].windwalk_state;
        let spd_before = w.players[0].base_speed_for_test();
        w.process_parry(Fix64::from_num(1.0 / 60.0));
        assert!(w.players[0].windwalk_state > before_ww, "招架应刷新风步");
        // 098c `CA` 4157：`gR(nr,hR(nr)+Dr/2)`（`Dr=200`）⇒ 招架时**自身移速 +100**。§21.2⑦
        let spd_after = w.players[0].base_speed_for_test();
        assert!(
            (spd_after - spd_before - Fix64::from_num(100.0)).abs() < Fix64::from_num(0.01),
            "招架应 +100 移速：{spd_before:?} -> {spd_after:?}"
        );
        assert!(!w.players[0].parry_ready, "招架后 gr 应进入冷却");
        assert!(w.players[0].parry_cd > Fix64::ZERO);
        assert!(w.players[1].kb_vel != Vec2::ZERO, "攻击者应被击退");
        assert!(w.players[0].kb_vel != Vec2::ZERO, "风步者自己应被击退");
        // 方向：敌人沿 +x 远离风步者（kb_vel.x > 0）；风步者沿 −x 远离敌人（< 0）。
        assert!(w.players[1].kb_vel.x > Fix64::ZERO, "敌人应被推离风步者（+x）");
        assert!(w.players[0].kb_vel.x < Fix64::ZERO, "风步者应被推离敌人（−x）");
        assert!(w.players[0].contact_by_enemy.is_none(), "瞬态应被清除");

        // `NA`：0.5s 后 `gr` 恢复（仍在风步）。
        w.process_parry(Fix64::from_num(0.6));
        assert!(w.players[0].parry_ready, "0.5s 后应恢复招架就绪");
    }

    #[test]
    fn windwalk_parry_retimes_stealth_and_speed_to_the_same_deadline() {
        let dt = Fix64::from_num(1.0 / 64.0);
        for elapsed_ticks in [0, 256] {
            let mut w = World::new(2, 42);
            w.obstacles.clear();
            w.sandbox = true;
            w.players[0].team = 0;
            w.players[1].team = 1;
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(Fix64::from_num(500.0), Fix64::ZERO);
            w.players[0].item_fx.buff_dur_mult = 1.25;
            w.players[0].dur_mult = 1.2;
            w.players[0].forms[SkillId::S010.as_u32() as usize] = true;
            let baseline_speed = w.players[0].base_speed_for_test();
            w.step(vec![
                PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            for _ in 0..elapsed_ticks {
                w.step(vec![PlayerInput::default(); 2], dt);
            }
            let before = w.players[0].windwalk_state;
            let expected = (before + Fix64::from_num(1.5 * 1.25)).min(Fix64::from_num(5.0));
            assert!(before > Fix64::ZERO);
            assert_eq!(expected == Fix64::from_num(5.0), elapsed_ticks == 0);
            w.players[0].contact_by_enemy = Some(1);
            w.process_parry(dt);
            assert_eq!(w.players[0].windwalk_state, expected);

            let snapshot = crate::world_ser::world_to_bytes(&w);
            let mut w = crate::world_ser::world_from_bytes(&snapshot).expect("restore windwalk snapshot");
            assert_eq!(crate::world_ser::world_to_bytes(&w), snapshot);
            let expiry_ticks = (expected / dt).ceil().to_num::<u32>();
            for _ in 1..expiry_ticks {
                w.step(vec![PlayerInput::default(); 2], dt);
            }
            let p = &w.players[0];
            assert!(p.stealth(), "stealth must survive until one tick before expiry");
            assert_eq!(p.base_speed_for_test(), baseline_speed + Fix64::from_num(100.0));
            assert!(p.parry_ready, "parry should be ready before windwalk expires");
            w.step(vec![PlayerInput::default(); 2], dt);
            let p = &w.players[0];
            assert!(!p.stealth(), "stealth must expire at the refreshed deadline");
            assert_eq!(p.base_speed_for_test(), baseline_speed, "speed must expire at the refreshed deadline");
            assert_eq!(p.windwalk_state, Fix64::ZERO);
            assert!(!p.parry_ready);
            assert_eq!(p.parry_cd, Fix64::ZERO);
        }
    }

    #[test]
    fn windwalk_parry_ignores_allies_and_non_windwalkers() {
        let mut w = World::new(2, 42);
        w.obstacles.clear();
        // 同队伤害 → 不招架。
        w.players[0].team = 0;
        w.players[1].team = 0;
        w.players[0].windwalk_state = Fix64::from_num(1.0);
        w.players[0].parry_ready = true;
        w.players[0].contact_by_enemy = Some(1);
        w.process_parry(Fix64::from_num(1.0 / 60.0));
        assert!(w.players[0].parry_ready, "同队接触不应触发招架");
        assert!(w.players[0].kb_vel == Vec2::ZERO);
        // 非风步 → 不招架。
        w.players[1].team = 1;
        w.players[0].windwalk_state = Fix64::ZERO;
        w.players[0].contact_by_enemy = Some(1);
        w.process_parry(Fix64::from_num(1.0 / 60.0));
        assert!(w.players[1].control.is_none(), "非风步不应触发招架");
    }

    #[test]
    fn casting_a_skill_ends_windwalk() {
        // 098c：疾风步期间**施放其它技能** → 提前结束风步（隐身消失、风步计时清零、
        // 招架就绪/冷却重置，风步附带的移速 buff 一并移除），而不是等计时到期。
        let mut w = World::new(2, 4242);
        w.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].team = 0;
        w.players[1].team = 1;
        w.players[0].pos = Vec2::ZERO;
        w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        // 进入风步状态（隐身 + 移速 + 风步计时 + 招架就绪）。
        w.players[0].windwalk_state = Fix64::from_num(5.0);
        w.players[0].set_windwalk_buffs(100.0);
        w.players[0].parry_ready = true;
        assert!(w.players[0].stealth());
        w.players[0].add_buff(BuffKind::FlatSpeed(60.0), 7.0);
        w.players[0].add_buff(BuffKind::Speed(1.1), 7.0);

        // 施放火球（非风步技能）→ 施法成功的那一帧应立即结束风步。
        let input = vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        w.step(input, dt);
        assert!(!w.players[0].stealth(), "施法后应现形（清除 Stealth）");
        assert_eq!(w.players[0].windwalk_state, Fix64::ZERO, "施法后风步计时应清零");
        assert!(!w.players[0].parry_ready, "施法后招架就绪应清除");
        assert!(
            !w.players[0].has_buff(BuffKind::WindwalkSpeed(0.0)),
            "风步附带的移速 buff 应随风步结束而移除"
        );
        assert!(w.players[0].has_buff(BuffKind::FlatSpeed(0.0)));
        assert_eq!(w.players[0].buff_value(BuffKind::Speed(0.0)), 1.1);
    }

    #[test]
    fn casting_a_spell_cancels_the_charge_hit() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = World::new(2, 4242);
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            if !world.players[0].caster.is_busy() {
                break;
            }
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        assert!(!world.players[0].caster.is_busy());
        assert!(world.players[0].charging && world.players[0].kick.is_some());
        let snapshot = crate::world_ser::world_to_bytes(&world);
        world = crate::world_ser::world_from_bytes(&snapshot).expect("restore an active charge");
        assert_eq!(world.players[0].kick.unwrap().kind, KickKind::WindwalkCharge);

        let aim = -world.players[1].pos;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(aim))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(world.players[0].caster.is_busy());
        assert!(!world.players[0].charging && !world.players[0].stealth());

        world.players[1].pos = world.players[0].pos + Vec2::new(Fix64::ONE, Fix64::ZERO);
        let hp = world.players[1].hp;
        resolve_player_collisions(&mut world.players, dt, Fix64::ONE, Fix64::ONE);
        assert_eq!(world.players[1].hp, hp, "the ended charge cannot hit a later contact");
    }

    #[test]
    fn ending_windwalk_preserves_a_rearmed_ricochet_kick() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = World::new(1, 4242);
        world.step(vec![PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() }], dt);
        let player = &mut world.players[0];
        assert!(player.charging);

        // A delayed wall ricochet can replace the contact hit during charge.
        let ricochet = Kick { kind: KickKind::Contact, ..player.kick.unwrap() };
        player.ricochet_kick = Some(ricochet);
        player.ricochet_pending = Some(dt);
        player.ricochet_window = Fix64::ONE;
        player.tick_buffs(dt);
        assert_eq!(player.kick, Some(ricochet));
        player.end_windwalk();
        assert!(!player.charging);
        assert_eq!(player.kick, Some(ricochet));
    }

    #[test]
    fn enemy_contact_marks_contact_by_enemy() {
        // 接触敌方时在两个方向都标记瞬态（供 `process_parry` 判定）。
        let mut w = World::new(2, 9);
        w.players[0].team = 0;
        w.players[1].team = 1;
        w.players[0].pos = Vec2::ZERO;
        w.players[1].pos = Vec2::new(Fix64::from_num(1.0), Fix64::ZERO);
        let _ = resolve_player_collisions(&mut w.players, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        assert_eq!(w.players[0].contact_by_enemy, Some(1));
        assert_eq!(w.players[1].contact_by_enemy, Some(0));
        // 同队接触不标记。
        w.players[1].team = 0;
        w.players[0].contact_by_enemy = None;
        let _ = resolve_player_collisions(&mut w.players, Fix64::from_num(1.0 / 60.0), Fix64::ONE, Fix64::ONE);
        assert_eq!(w.players[0].contact_by_enemy, None, "同队不应标记");
    }

    #[test]
    fn explode_at_scales_with_damage_mult() {
        // AoE（陨石/新星等经 explode_at）也应乘全局伤害倍率（098c 在 hI 入口乘 Gn）。
        let mut a = World::new(2, 321);
        a.obstacles.clear();
        a.players[1].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO);
        let mut b = World::new(2, 321);
        b.obstacles.clear();
        b.players[1].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO);
        b.damage_mult = Fix64::from_num(2.0);
        let hp_a = a.players[1].hp;
        let hp_b = b.players[1].hp;
        let at = |w: &mut World| {
            w.explode_at(
                Vec2::new(Fix64::from_num(2.0), Fix64::ZERO),
                0,
                Fix64::from_num(1.0),
                Fix64::from_num(10.0),
                Fix64::ZERO,
                false,
                DeniedMode::Off,
                DmgFalloff::None,
                KbAttn::Radius,
            )
        };
        at(&mut a);
        at(&mut b);
        let da = (hp_a - a.players[1].hp).to_num::<f64>();
        let db = (hp_b - b.players[1].hp).to_num::<f64>();
        assert!(da > 0.0, "基础 AoE 伤害应 > 0");
        assert!((db - 2.0 * da).abs() < 1e-6, "AoE 应乘 damage_mult：da={da} db={db}");
    }

    #[test]
    fn configure_mults_scales_damage_and_lava() {
        // configure_mults 存储三倍率
        let mut w0 = World::new(1, 1);
        w0.configure_mults(1.5, 0.5, 0.0);
        assert_eq!(w0.damage_mult, Fix64::from_num(1.5));
        assert_eq!(w0.knockback_mult, Fix64::from_num(0.5));
        assert_eq!(w0.lava_damage_mult, Fix64::ZERO);

        // 伤害倍率：同一伤害，damage_mult=2 → 掉血翻倍
        let mut a = World::new(2, 123);
        a.obstacles.clear();
        let mut b = World::new(2, 123);
        b.obstacles.clear();
        b.damage_mult = Fix64::from_num(2.0);
        a.damage_player(1, Fix64::from_num(10.0), Some(0));
        b.damage_player(1, Fix64::from_num(10.0), Some(0));
        let da = (a.players[1].max_hp - a.players[1].hp).to_num::<f64>();
        let db = (b.players[1].max_hp - b.players[1].hp).to_num::<f64>();
        assert!(da > 0.0, "基础伤害应 > 0");
        assert!((db - 2.0 * da).abs() < 1e-6, "damage_mult=2 应双倍，da={da} db={db}");

        // 岩浆倍率：0 = 关闭出界伤害
        let mut w = World::new(1, 123);
        w.obstacles.clear();
        w.players[0].pos = Vec2::new(w.arena_radius + Fix64::from_num(10.0), Fix64::ZERO);
        w.lava_damage_mult = Fix64::ZERO;
        let hp0 = w.players[0].hp;
        let none = vec![PlayerInput::default()];
        for _ in 0..30 {
            w.step(none.clone(), Fix64::from_num(1.0 / 60.0));
        }
        assert_eq!(w.players[0].hp, hp0, "lava_damage_mult=0 应关闭岩浆伤害");
    }

    /// 熔岩靴**被动** `To` 倍率（098c `bD` h00C：`.96/.94/.92`）：无激活窗口也减伤 4/6/8%。
    #[test]
    fn lava_boots_passive_resist() {
        let run = |item: Option<crate::item::ItemId>| -> f64 {
            let mut w = World::new(1, 1305);
            w.obstacles.clear();
            w.base_regen = 0.0;
            if let Some(b) = item {
                w.players[0].set_items(&[b]);
            }
            w.players[0].pos = Vec2::new(w.arena_radius + Fix64::from_num(10.0), Fix64::ZERO);
            let hp0 = w.players[0].hp;
            let none = vec![PlayerInput::default()];
            for _ in 0..30 {
                w.step(none.clone(), Fix64::from_num(1.0 / 60.0));
            }
            (hp0 - w.players[0].hp).to_num::<f64>()
        };
        let no = run(None);
        let b1 = run(Some(crate::item::ItemId::LavaBoots1));
        let b3 = run(Some(crate::item::ItemId::LavaBoots3));
        assert!(no > 0.0, "出圈应掉血");
        assert!((b1 / no - 0.96).abs() < 0.05, "靴1 被动应 ≈×.96，实际 {:.3}", b1 / no);
        assert!((b3 / no - 0.92).abs() < 0.05, "靴3 被动应 ≈×.92，实际 {:.3}", b3 / no);
    }

    /// 098c nova 在岩浆上的 `kC`/`FX` 结构差异（**三招不一致**，以代码为准）：
    /// `mC`(S001)/`QC`(S021) = `if kC then ... else FX` ⇒ 激活 kC **免自伤**；
    /// `qC`(S020) = `if kC endif` 后**无条件** `FX(ii,20)` ⇒ 仍自伤。
    #[test]
    fn nova_on_lava_boots_kc_vs_self_damage_matches_098c() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let run = |skill: SkillId, boots: bool| -> f64 {
            let mut w = World::new(1, 1307);
            w.obstacles.clear();
            w.base_regen = 0.0;
            if boots {
                w.players[0].set_items(&[crate::item::ItemId::LavaBoots1]);
            }
            w.players[0].pos = Vec2::new(w.arena_radius + Fix64::from_num(10.0), Fix64::ZERO);
            let hp0 = w.players[0].hp.to_num::<f64>();
            w.step(vec![PlayerInput { cast: Some((skill, None)), ..Default::default() }], dt);
            let none = vec![PlayerInput::default()];
            for _ in 0..90 {
                w.step(none.clone(), dt);
            }
            hp0 - w.players[0].hp.to_num::<f64>()
        };
        let s001_boots = run(SkillId::S001, true);
        let s001_none = run(SkillId::S001, false);
        let s020_boots = run(SkillId::S020, true);
        assert!(s001_boots < 12.0, "S001+鞄：kC 应免自伤（仅岩浆伤），实际 {s001_boots:.1}");
        assert!(
            s001_none > s001_boots + 8.0,
            "S001 无鞄应多出 10 自伤，实际 {s001_none:.1} vs {s001_boots:.1}"
        );
        assert!(
            s020_boots > s001_boots + 12.0,
            "S020+鞄：`qC` 仍无条件 FX(20)，实际 {s020_boots:.1} vs S001 {s001_boots:.1}"
        );
    }

    /// 鲜血之剑的回血是**天罚专属**（`mC` 的 `DX((Zr+1)*n)`）：普通伤害不回血。
    #[test]
    fn blood_sword_heals_only_on_smite() {
        let mut w = World::new(2, 1306);
        w.obstacles.clear();
        w.base_regen = 0.0;
        w.players[0].set_items(&[crate::item::ItemId::BloodSword1]);
        w.players[0].hp = Fix64::from_num(50.0);
        let hp0 = w.players[0].hp;
        w.damage_player(1, Fix64::from_num(10.0), Some(0));
        assert_eq!(w.players[0].hp, hp0, "普通伤害不应触发鲜血之剑回血");
    }

    #[test]
    fn item_effects_lava_passive_and_mask() {
        // 数据面：熔岩靴被动倍率、死亡面具无额外平回。
        use crate::item::{aggregate, ItemId};
        assert_eq!(aggregate(&[ItemId::LavaBoots1]).lava_passive_mult, 0.96);
        assert_eq!(aggregate(&[ItemId::LavaBoots2]).lava_passive_mult, 0.94);
        assert_eq!(aggregate(&[ItemId::LavaBoots3]).lava_passive_mult, 0.92);
        assert_eq!(ItemId::FireMask.def().fx.smite_recover, 0.0, "死亡面具无天罚恢复（098c 仅 vi+3/−0.03回复）");
        assert_eq!(ItemId::BloodSword1.def().fx.smite_recover, 2.0, "鲜血之剑天罚减张力 (Zr+1)=2");
        assert_eq!(ItemId::BloodSword2.def().fx.smite_recover, 3.0);
    }

    #[test]
    fn terrain_modes_control_pillar_and_ice() {
        // 柱子/冰面模式（我们自己的设置）：0=关闭 2=必有。
        let mut w = World::new(2, 777);
        w.configure_terrain(0, 0);
        assert!(w.obstacles.is_empty(), "pillar_mode=0 应无柱子");
        assert!(w.ice.is_empty(), "ice_mode=0 应无冰面");
        let mut w2 = World::new(2, 777);
        w2.configure_terrain(2, 2);
        assert!(!w2.obstacles.is_empty(), "pillar_mode=2（每局必有）应至少 1 根");
        assert!(!w2.ice.is_empty(), "ice_mode=2（每局必有）应至少 1 块");
    }

    #[test]
    fn configure_regen_overrides_base_regen() {
        let mut world = World::new(1, 1003);
        world.configure_regen(2.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].hp = Fix64::from_num(50.0);
        for _ in 0..60 {
            world.step(vec![PlayerInput::default()], dt);
        }
        let gained = world.players[0].hp.to_num::<f64>() - 50.0;
        assert!((gained - 2.0).abs() < 0.05, "1s 应回 2.0，实际 {gained}");
    }

    /// 098c **基础回血 0.5/s**（`In=.05` 每 0.1s；同 tick 的岩浆 `To=.9`=9/s 为同刻度佐证）
    /// ——物品回复（斗篷）在其上叠加；灼烧禁疗。
    #[test]
    fn hp_regen_base_plus_item_and_blocked_by_scorch() {
        let mut world = World::new(1, 967);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].hp = Fix64::from_num(50.0);
        world.step(vec![PlayerInput::default()], dt);
        let none = vec![PlayerInput::default()];
        // 无物品：基础 0.5/s → 2s 回 1.0
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        let base = world.players[0].hp.to_num::<f64>() - 50.0;
        assert!((base - 1.0).abs() < 0.05, "基础回血 2s 应回 1.0（0.5/s），实际 {base}");
        // 斗篷 3（+0.4/s）→ 合计 0.9/s，2s 回 1.8
        world.players[0].set_items(&[crate::item::ItemId::Cloak3]);
        world.players[0].hp = Fix64::from_num(50.0);
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        let gained = world.players[0].hp.to_num::<f64>() - 50.0;
        assert!((gained - 1.8).abs() < 0.05, "基础 0.5 + 斗篷 0.4 = 0.9/s，2s 应回 1.8，实际 {gained}");
        // 灼烧 → 禁疗（含基础与物品回复）
        world.players[0].hp = Fix64::from_num(50.0);
        world.players[0].add_buff(BuffKind::Scorched, 4.0);
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        assert!(near(world.players[0].hp, 50.0, 0.001), "灼烧期间不应回血，实际 {:?}", world.players[0].hp);
    }

    /// S001 天罚：以自身为中心 nova——伤附近敌人但不伤自己（exclude_owner）。
    #[test]
    fn s001_smiting_nova_hits_enemies_not_self() {
        let mut world = World::new(3, 963);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO); // 120 < 250 内
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(8.0), Fix64::ZERO); // 480 > 250 外
        world.players[2].move_target = None;
        let (hp0, hp1, hp2) = (world.players[0].hp, world.players[1].hp, world.players[2].hp);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(); 3];
        for _ in 0..60 {
            world.step(none.clone(), dt); // windup 0.7s
        }
        // 098c 实证：nova 对施法者自身也扣血（用户文档「包括自己！」）——但无自击退
        assert_eq!(world.players[0].hp, hp0 - Fix64::from_num(10), "天罚应自伤 10（无击退）");
        assert!(world.players[1].hp < hp1, "250 内敌人应受伤");
        assert_eq!(world.players[2].hp, hp2, "250 外敌人不应受伤");
    }

    /// S001 天罚：250 内伤害**满额、不随距离衰减**（原版 `mI` 的 `1-d/1000` 只乘击退）。
    /// 回归：曾误把 `DmgFalloff::Mul(1000)` 也传给伤害，导致边缘只打 75%。
    #[test]
    fn s001_smiting_damage_full_at_radius_edge() {
        let mut world = World::new(2, 9123);
        world.base_regen = 0.0;
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 正好落在半径边缘 250：应命中，且伤害满额（不做距离衰减）。
        world.players[1].pos = Vec2::new(Fix64::from_num(250.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..60 {
            world.step(none.clone(), dt); // windup 0.7s
        }
        let drop = (hp1 - world.players[1].hp).to_num::<f64>();
        assert!((drop - 10.0).abs() < 1e-6, "边缘 250 应吃满额 10（不随距离衰减），实际 {drop}");
    }

    /// S020 灾变：三级递进——伤害随 stage 递增且 stage 循环。
    #[test]
    fn s020_catastrophe_stages_escalate_and_cycle() {
        let mut world = World::new(2, 964);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO); // 180 < 300/400
        world.players[1].move_target = None;
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut drops: Vec<f64> = Vec::new();
        for stage in 0..3 {
            // 上一级的衰减击退（D8，位移 ~1400 且 3.5s 内持续）会把敌人推出半径——
            // 每轮拉回原位并清掉残留击退 control 再放。
            world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
            world.players[1].control = None;
            world.players[1].kb_vel = Vec2::ZERO;
            world.players[1].move_target = None;
            let hp = world.players[1].hp;
            // 清冷却以连放（灾变 CD 3s）
            world.players[0].caster = crate::skill::Caster::new();
            world.step(vec![
                PlayerInput { cast: Some((SkillId::S020, None)), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            for _ in 0..60 {
                world.step(none.clone(), dt);
            }
            let drop = (hp - world.players[1].hp).to_num::<f64>();
            drops.push(drop);
            let expect_stage = (stage + 1) % 3;
            assert_eq!(world.players[0].catastrophe_stage, expect_stage, "stage 应递进循环");
        }
        assert!(drops[0] > 0.0 && drops[1] > drops[0], "第二级伤害应高于第一级：{drops:?}");
        // 第三级半径 400（伤害也更高）；三级后回到 stage 0
        assert!(drops[2] > drops[1], "第三级应最强：{drops:?}");
    }

    /// S002 闪电命中敌方弹体（098c `Bb`：`nv==2` → 触发其 `Jv` 销毁）。
    #[test]
    fn s002_lightning_intercepts_enemy_projectile() {
        let mut world = World::new(2, 0x9002);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].team = 0;
        world.players[1].team = 1;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(Fix64::ZERO, d60(10.0)); // 不在射线上
        world.players[1].move_target = None;
        // 敌方弹体停在射线上（+x 180）。
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Straight,
                vel: Vec2::ZERO,
                speed: Fix64::from_num(600.0),
                radius: Fix64::from_num(25.0),
                remaining: Fix64::from_num(5.0),
                life: Fix64::from_num(5.0),
                gx: Fix64::from_num(5.0),
                pillar_dmg: Fix64::from_num(5.0),
                kb_ji: Fix64::ONE,
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                out_dist: Fix64::ZERO,
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::ZERO,
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::ReflectTransfer,
                direct_dmg: None,
                chase: None,
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::new(d60(3.0), Fix64::ZERO),
            alive: true,
        });
        world.players[0].caster = crate::skill::Caster::new();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S002, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(
            !world.projectiles.iter().any(|p| p.alive && p.owner == 1 && matches!(p.kind, ProjectileKind::W098b { .. })),
            "敌方弹体应被闪电引爆并销毁"
        );
    }

    fn fireball_collision_fixture(paths: &[(i32, i32, i32)]) -> World {
        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut world = World::new(paths.len() as u32, 2195);
        world.obstacles.clear();
        world.ice.clear();
        world.sandbox = true;
        for (id, player) in world.players.iter_mut().enumerate() {
            player.pos = point(-500, 200 + 200 * id as i32);
            player.team = u8::from(id != 0);
        }
        let casts: Vec<_> = (0..paths.len() as u32)
            .map(|id| (id, SkillId::S000, Some(point(800, 0))))
            .collect();
        execute_effects(&mut world, &casts);
        assert_eq!(world.projectiles.len(), paths.len());
        for (projectile, &(x, y, vx)) in world.projectiles.iter_mut().zip(paths) {
            projectile.pos = point(x, y);
            let ProjectileKind::W098b { vel, radius, is_fireball, .. } = &mut projectile.kind else {
                panic!("expected a fireball");
            };
            assert!(*is_fireball);
            assert_eq!(*radius, Fix64::from_num(25));
            *vel = point(vx, 0);
        }
        world
    }

    #[test]
    fn hostile_fireballs_intercept_between_frame_endpoints() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut hit = fireball_collision_fixture(&[(-8, 0, 1000), (8, 49, -1000)]);
        let mut near_miss = hit.clone();
        near_miss.projectiles[1].pos.y = Fix64::from_num(51);
        let mut friendly = hit.clone();
        friendly.players[1].team = 0;
        let mut masked = hit.clone();
        let ProjectileKind::W098b { col_mask, .. } = &mut masked.projectiles[1].kind else {
            unreachable!("expected fireball");
        };
        *col_mask &= !W098B_COL_MISSILE;
        for world in [&mut near_miss, &mut friendly, &mut masked] {
            world.step_projectiles(dt, &[]);
            assert_eq!(world.projectiles.len(), 2);
        }

        hit.step_projectiles(dt, &[]);
        assert!(hit.projectiles.is_empty(), "the paths intersect even though both frame endpoints miss");
    }

    #[test]
    fn fireball_sweeps_a_moving_player_using_only_its_live_path() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut hit = fireball_collision_fixture(&[(0, 0, 0), (500, 500, 0)]);
        hit.projectiles.pop();
        let reach = hit.players[1].radius + Fix64::from_num(25);
        hit.projectiles[0].pos.x = reach - Fix64::from_num(0.1);
        let ProjectileKind::W098b { vel, .. } = &mut hit.projectiles[0].kind else {
            panic!("expected a fireball");
        };
        vel.y = Fix64::from_num(1000);
        let target = &mut hit.players[1];
        target.pos = Vec2::new(Fix64::ZERO, Fix64::from_num(-5));
        target.dash_active = true;
        target.dash_vel = Vec2::new(Fix64::ZERO, Fix64::from_num(1600));
        let mut miss = hit.clone();
        miss.projectiles[0].pos.x = reach + Fix64::from_num(0.1);
        let mut expires = hit.clone();
        if let ProjectileKind::W098b { remaining, .. } = &mut expires.projectiles[0].kind {
            *remaining = Fix64::from_num(0.002);
        }
        let mut shield = hit.clone();
        shield.players[1].add_buff_fixed(BuffKind::Reflect, 1.0);
        let mut restored = crate::world_ser::world_from_bytes(&crate::world_ser::world_to_bytes(&hit))
            .expect("restore before impact");
        for world in [&mut hit, &mut miss, &mut expires, &mut shield, &mut restored] {
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        assert_eq!(hit.players[1].last_hit_by, Some(0));
        assert!(hit.projectiles.is_empty());
        assert_eq!(miss.players[1].last_hit_by, None);
        assert_eq!(miss.projectiles.len(), 1);
        assert_eq!(expires.players[1].last_hit_by, None);
        assert!(expires.projectiles.is_empty());
        assert_eq!(shield.projectiles.len(), 1);
        assert_eq!(shield.projectiles[0].owner, 1);
        assert_eq!(shield.players[1].last_hit_by, None);
        assert_eq!(crate::world_ser::state_hash(&hit), crate::world_ser::state_hash(&restored));
    }

    #[test]
    fn fireball_interception_competes_with_the_player_and_shield() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for shield in [false, true] {
            let mut base = fireball_collision_fixture(&[(-64, 0, 1000), (-13, 0, 0)]);
            base.players[1].pos = Vec2::ZERO;
            if shield {
                base.players[1].add_buff_fixed(BuffKind::Reflect, 1.0);
            }
            let mut interception_first = base.clone();
            let mut tied = base.clone();
            let mut player_first = base;
            player_first.projectiles[1].pos.x = Fix64::from_num(-3);
            tied.projectiles[1].pos.x = -(tied.players[1].radius + Fix64::from_num(25)) + Fix64::from_num(50);
            interception_first.step_projectiles(dt, &[]);
            player_first.step_projectiles(dt, &[]);
            tied.step_projectiles(dt, &[]);

            assert!(interception_first.projectiles.is_empty());
            assert_eq!(interception_first.players[1].last_hit_by, None);
            assert_eq!(player_first.projectiles.len(), if shield { 2 } else { 1 });
            assert!(player_first.projectiles.iter().all(|projectile| projectile.owner == 1));
            assert_eq!(player_first.players[1].last_hit_by, if shield { None } else { Some(0) });
            assert_eq!(tied.projectiles.len(), player_first.projectiles.len(), "world contact wins a tie");
            assert_eq!(tied.players[1].last_hit_by, player_first.players[1].last_hit_by);
        }
    }

    #[test]
    fn fireball_interception_competes_with_the_pillar() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut interception_first = fireball_collision_fixture(&[(-64, 0, 1000), (-64, 49, 0)]);
        interception_first.obstacles.push(Obstacle::new(Vec2::ZERO, 30.0));
        let mut pillar_first = interception_first.clone();
        pillar_first.projectiles[1].pos.x = Fix64::from_num(-42);
        interception_first.step_projectiles(dt, &[]);
        pillar_first.step_projectiles(dt, &[]);

        assert!(interception_first.projectiles.is_empty());
        assert_eq!(interception_first.obstacles[0].hp, 40);
        assert_eq!(pillar_first.obstacles[0].hp, 33);
        assert_eq!(pillar_first.projectiles.len(), 1);
        assert_eq!(pillar_first.projectiles[0].owner, 1);
    }

    #[test]
    fn fireball_interception_reconsiders_a_pillar_destroyed_earlier_in_the_tick() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut early_break = fireball_collision_fixture(&[
            (-64, 0, 1000), (-42, 49, 0), (59, 0, -1000),
        ]);
        early_break.obstacles.push(Obstacle { hp: 7, ..Obstacle::new(Vec2::ZERO, 30.0) });
        let mut late_break = early_break.clone();
        late_break.projectiles[2].pos.x = Fix64::from_num(69);
        let mut survives_first_hit = early_break.clone();
        survives_first_hit.obstacles[0].hp = 14;
        let mut reversed = early_break.clone();
        reversed.projectiles.reverse();

        for (world, owners) in [
            (&mut early_break, &[][..]),
            (&mut reversed, &[][..]),
            (&mut late_break, &[1, 2][..]),
            (&mut survives_first_hit, &[1][..]),
        ] {
            world.step_projectiles(dt, &[]);
            assert!(world.obstacles.is_empty());
            assert_eq!(world.projectiles.iter().map(|p| p.owner).collect::<Vec<_>>(), owners);
            assert_eq!(world.combat_events.iter().filter(|event| matches!(event, CombatEvent::PillarBreak { .. })).count(), 1);
        }
    }

    #[test]
    fn fireball_interception_honors_both_remaining_lifetimes() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for expiring in [0, 1] {
            let base = fireball_collision_fixture(&[(-64, 0, 1000), (-12, 0, 0)]);
            for (lifetime, survivors) in [(0.006, 0), (0.001, 1)] {
                let mut world = base.clone();
                let ProjectileKind::W098b { remaining, .. } = &mut world.projectiles[expiring].kind else {
                    panic!("expected a fireball");
                };
                *remaining = Fix64::from_num(lifetime);
                world.step_projectiles(dt, &[]);
                assert_eq!(world.projectiles.len(), survivors, "projectile {expiring}, lifetime {lifetime}");
            }
        }
    }

    #[test]
    fn fireball_does_not_hit_across_an_expiring_shadow_teleport() {
        let mut world = fireball_collision_fixture(&[(0, 0, 1000), (500, 500, 0)]);
        world.projectiles.pop();
        let target = &mut world.players[1];
        target.pos.y = Fix64::from_num(-100);
        target.pos.x = Fix64::ZERO;
        let destination = Vec2::new(Fix64::ZERO, Fix64::from_num(100));
        target.shadow_anchor = Some(destination);
        target.shadow_window = Fix64::from_num(0.001);
        world.step(vec![PlayerInput::default(); 2], Fix64::from_num(1.0 / 60.0));
        assert_eq!(world.players[1].pos, destination);
        assert_eq!(world.players[1].last_hit_by, None);
        assert_eq!(world.projectiles.len(), 1);
    }

    #[test]
    fn fireball_intercepts_the_earlier_of_two_hostile_fireballs() {
        for paths in [
            [(-55, 0, 1000), (3, 0, 0), (0, 0, 0)],
            [(-55, 0, 1000), (3, 0, 0), (-5, 0, 1000)],
        ] {
            let world = fireball_collision_fixture(&paths);
            for reverse in [false, true] {
                let mut run = world.clone();
                if reverse {
                    run.projectiles.reverse();
                }
                run.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
                assert_eq!(run.projectiles.len(), 1);
                assert_eq!(run.projectiles[0].owner, 1, "the later contact remains");
            }

            let mut restored = crate::world_ser::world_from_bytes(&crate::world_ser::world_to_bytes(&world))
                .expect("restore before impact");
            restored.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
            assert_eq!(restored.projectiles.len(), 1);
            assert_eq!(restored.projectiles[0].owner, 1);
        }
    }

    #[test]
    fn consumed_split_shot_does_not_intercept_or_explode_twice() {
        let mut world = fireball_collision_fixture(&[(400, 0, 0), (10, 0, 0), (-10, 0, 0)]);
        world.projectiles.remove(0);
        world.players[0].mastery[1] = 1;
        execute_effects(&mut world, &[(0, SkillId::S009, Some(Vec2::ZERO))]);
        let mut parent = world.projectiles.pop().expect("S009 casts a parent projectile");
        let ProjectileKind::W098b { vel, s009_role, .. } = &mut parent.kind else {
            panic!("expected a split shot");
        };
        assert_eq!(*s009_role, S009_ROLE_A_PARENT);
        *vel = Vec2::ZERO;
        parent.pos = Vec2::ZERO;
        world.projectiles.insert(0, parent);

        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
        assert_eq!(world.projectiles.iter().filter(|p| matches!(
            p.kind, ProjectileKind::W098b { s009_role: S009_ROLE_A_FRAGMENT, .. }
        )).count(), 1);
        assert_eq!(world.combat_events.iter().filter(|event| matches!(event, CombatEvent::Explode { .. })).count(), 1);
        assert!(world.projectiles.iter().any(|p| p.owner == 2));
    }

    #[test]
    fn lightning_detonation_inherits_fireball_owner_and_applies_radial_knockback() {
        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut base = World::new(3, 2102);
        base.obstacles.clear();
        base.ice.clear();
        base.sandbox = true;
        base.players[0].team = 0;
        base.players[1].team = 0;
        base.players[2].team = 1;
        base.players[0].pos = point(30, 0);
        base.players[1].pos = point(250, 200);
        base.players[2].pos = point(250, 115);
        let aim = point(800, 0);
        execute_effects(&mut base, &[(1, SkillId::S000, Some(aim))]);
        assert_eq!(base.projectiles.len(), 1);
        base.projectiles[0].pos = point(250, 0);

        for hp in [100, 5] {
            let mut world = base.clone();
            world.players[2].hp = Fix64::from_num(hp);
            execute_effects(&mut world, &[(0, SkillId::S002, Some(aim))]);
            assert!(!world.projectiles[0].alive);
            assert_eq!(world.players[2].last_hit_by, Some(1), "credit the fireball's owner");
            assert_eq!(world.damage_matrix[0][2], Fix64::ZERO);
            assert!(world.damage_matrix[1][2] > Fix64::from_num(5));
            assert_eq!(world.players[0].hp, base.players[0].hp);
            assert_eq!(world.players[1].hp, base.players[1].hp);
            assert_eq!(world.players[0].kb_vel, Vec2::ZERO);
            assert_eq!(world.players[1].kb_vel, Vec2::ZERO);
            if hp == 5 {
                assert_eq!(world.take_kills(), [(1, 2)]);
            } else {
                assert_eq!(world.players[2].kb_vel.x, Fix64::ZERO);
                assert!((world.players[2].kb_vel.y - Fix64::from_num(560)).abs() < Fix64::from_num(0.01),
                    "at half-radius lightning damage 7 gives 100 × 7 × 0.8");
            }
        }
    }

    fn point(x: i32, y: i32) -> Vec2 {
        Vec2::new(Fix64::from_num(x), Fix64::from_num(y))
    }

    fn reflected_fireball_for_lightning(shooter_mastery: u8, shield_mastery: u8, staff: bool) -> World {
        let mut world = World::new(3, 2102);
        world.sandbox = true;
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = point(-500, 0);
        world.players[0].team = 0;
        world.players[0].set_skill_level(SkillId::S000, 1);
        world.players[0].mastery[1] = shooter_mastery;
        world.players[0].item_fx.fireball_burn = staff;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].team = 1;
        world.players[1].set_skill_level(SkillId::S000, 5);
        world.players[1].mastery[1] = shield_mastery;
        world.players[2].pos = point(-400, 350);
        world.players[2].team = 0;
        execute_effects(&mut world, &[
            (0, SkillId::S000, Some(Vec2::ZERO)),
            (1, SkillId::S005, None),
        ]);
        world.projectiles[0].pos = point(-59, 0);
        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
        assert_eq!(world.projectiles.len(), 1);
        assert_eq!(world.projectiles[0].owner, 1);
        world
    }

    #[test]
    fn enemy_lightning_breaks_reflected_fireball_using_shield_owners_mastery() {
        for (shooter_mastery, shield_mastery) in [(0, 2), (2, 0)] {
            let mut world = reflected_fireball_for_lightning(shooter_mastery, shield_mastery, false);
            let center = world.projectiles[0].pos;
            world.players[0].pos = center + point(0, 185);
            world.players[2].pos = point(-400, 0);
            execute_effects(&mut world, &[(2, SkillId::S002, Some(center))]);
            assert!(!world.projectiles[0].alive);
            let damage = world.damage_matrix[1][0];
            if shield_mastery > 0 {
                let radius = Fix64::from_num(198.4);
                assert!(world.combat_events.iter().any(|event| matches!(
                    event, CombatEvent::Explode { radius: r, .. } if *r == radius
                )));
                let expected = Fix64::from_num(7) * (Fix64::from_num(0.3)
                    + Fix64::from_num(0.7) * (Fix64::ONE - Fix64::from_num(185) / radius));
                assert!((damage - expected).abs() < Fix64::from_num(0.0001), "damage {damage}");
            } else {
                assert_eq!(damage, Fix64::ZERO);
                assert!(!world.combat_events.iter().any(|event| matches!(event, CombatEvent::Explode { .. })));
            }
            assert_eq!(world.damage_matrix[2][0], Fix64::ZERO);
        }
    }

    #[test]
    fn allied_lightning_detonates_reflected_fireball_at_shield_owners_skill_level() {
        let mut world = reflected_fireball_for_lightning(0, 0, false);
        let center = world.projectiles[0].pos;
        world.players[0].pos = center + point(0, 115);
        world.players[1].pos = point(-400, 0);
        world.players[0].mana = 0.0;

        execute_effects(&mut world, &[(1, SkillId::S002, Some(center))]);

        assert!(!world.projectiles[0].alive);
        let damage = world.damage_matrix[1][0];
        // 1 级闪电 7 点、盾主 5 级火球 9.8 点，半径中点衰减到 0.8。
        assert!((damage - Fix64::from_num(8.96)).abs() < Fix64::from_num(0.0001), "damage {damage}");
        assert!((world.players[0].kb_vel.y - Fix64::from_num(560)).abs() < Fix64::from_num(0.01));
    }

    #[test]
    fn allied_lightning_passes_a_reflected_fire_staff_projectile() {
        let mut world = reflected_fireball_for_lightning(0, 0, true);
        let center = world.projectiles[0].pos;
        world.players[0].pos = point(-70, 0);
        world.players[1].pos = point(-400, 0);
        execute_effects(&mut world, &[(1, SkillId::S002, Some(center))]);
        assert!(world.projectiles[0].alive);
        assert_eq!(world.damage_matrix[1][0], Fix64::from_num(7));
    }

    /// S002 闪电 `xi>0`（范围精通）命中时在撞击点做 AoE（098c `Bb` → `sI`）。
    #[test]
    fn s002_lightning_xi_aoe_splashes() {
        let mut world = World::new(3, 0x9003);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        world.players[0].team = 0;
        world.players[1].team = 1;
        world.players[2].team = 1;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].mastery[1] = 5; // 范围精通 → AoE 半径 160*(1+.12*5)=256
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO); // 直击（180）
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(3.0), d60(2.0)); // 距撞击点 120 < 256
        world.players[2].move_target = None;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        world.players[0].caster = crate::skill::Caster::new();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S002, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 3];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[2].hp < hp2, "范围精通>0 时闪电应溅射到撞击点附近（实际 hp2 {hp2} -> {}）", world.players[2].hp);
        // 098c `Bb`：直击者加入 `Iv` 位集 → `sI`→`pI` **跳过直击者** ⇒ 直击者只吃 `mI(cX)` 直伤（≈7），
        // **不再**叠同点 AoE（否则 ≈2×7=14）。§21.1
        let d1 = (hp1 - world.players[1].hp).to_num::<f64>();
        assert!(d1 > 4.0 && d1 < 10.0, "直击者应只吃直伤（≈7，不含同点 AoE）：{d1}");
        assert_eq!(world.damage_matrix[0][1], hp1 - world.players[1].hp);
        assert_eq!(world.damage_matrix[0][2], hp2 - world.players[2].hp);
    }

    /// S018B 力场弹（098c `Mc`）：**850/s 飞行弹**到点才生成力场（非立即），且飞行弹不参与碰撞。
    #[test]
    fn s018b_force_field_spawns_after_travel() {
        let mut world = World::new(2, 0x8018);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S018.as_u32() as usize] = true; // B = 力场
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut saw_travel = false;
        let mut saw_star_before_travel_gone = false;
        let mut travel_gone_at = None;
        for f in 0..120 {
            world.step(none.clone(), dt);
            let travel = world.projectiles.iter().any(|p| matches!(&p.kind, ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::StarField, .. }));
            let star = world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Star { .. }));
            if travel {
                saw_travel = true;
                if star {
                    saw_star_before_travel_gone = true; // 飞行中不应已有力场
                }
            } else if saw_travel && travel_gone_at.is_none() {
                travel_gone_at = Some(f);
            }
            if saw_travel && star {
                break;
            }
        }
        assert!(saw_travel, "S018B 应有 850/s 飞行弹（`on_hit=StarField`）");
        assert!(!saw_star_before_travel_gone, "力场应在飞行到点后才生成（不应飞行中已有）");
        assert!(
            world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Star { .. })),
            "飞行到位后应生成力场"
        );
    }

    /// S019 链弹 `Av[+1/+3]`（无 `Av[+2]`）→ **不与其他弹体互撞**（已加入 `col_mask`）。
    #[test]
    fn s019_chain_does_not_collide_with_missiles() {
        let mut world = World::new(2, 0x9019);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut cm = None;
        for _ in 0..30 {
            if cm.is_some() {
                break;
            }
            world.step(none.clone(), dt);
            cm = world.projectiles.iter().find_map(|p| match &p.kind {
                ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::ChainPull | crate::skill::W098bOnHit::RedChain, col_mask, .. } => Some(*col_mask),
                _ => None,
            });
        }
        let cm = cm.expect("应生成链弹");
        assert_eq!(cm & W098B_COL_MISSILE, 0, "链弹不应与弹体互撞（Av[+2]=false）");
        assert_ne!(cm & W098B_COL_UNIT, 0, "链弹应命中单位");
        assert_ne!(cm & W098B_COL_OBSTACLE, 0, "链弹应与障碍/柱交互");
    }

    /// S020 灾变：施法者**固定自伤 20**（`FX(ii,20)`，下限 0.5 不致死）+ 张力 **+10**（`dX(ri,$A)`）。
    #[test]
    fn s020_catastrophe_caster_self_damage_and_tension() {
        let mut world = World::new(2, 0x8020);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(50.0), Fix64::ZERO); // 远离，避免被 AoE/击退影响
        world.players[1].move_target = None;
        let hp0 = world.players[0].hp;
        let mana0 = world.players[0].mana;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S020, None)), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let dmg = (hp0 - world.players[0].hp).to_num::<f64>();
        assert!((dmg - 20.0).abs() < 0.5, "施法者应固定自伤 20，实际 {dmg}");
        let manad = world.players[0].mana - mana0;
        assert!((manad - 10.0).abs() < 1e-6, "张力应 +10，实际 {manad}");
    }

    /// S021 虔诚（098c `QC`）：伤敌人；**治疗只给队友**（`gX!=ii`），施法者自身走 `else FX(cX)` = **自伤 10**。
    #[test]
    fn s021_devotion_hurts_enemy_and_self_damages_only() {
        let mut world = World::new(2, 965);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].hp = Fix64::from_num(50.0); // 半血施法者
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S021, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "虔诚应伤 250 内敌人");
        // 098c QC：虔诚自伤 10（FX 自扣）；**治疗只给队友**（JASS gX!=ii），FFA 下无队友 → 净 40
        assert!(near(world.players[0].hp, 40.0, 0.1), "FFA 下应只有自伤 10（净 40），实际 {:?}", world.players[0].hp);
    }

    /// S021 虔诚（队伍模式，B2）：500 内队友回血 cX/2 + 60 移速 4s；自己不自奶。
    #[test]
    fn s021_devotion_heals_teammates_in_team_mode() {
        let mut world = World::new(3, 986);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        // 0/1 同队 0，2 为敌人；施法者半血站桩，队友贴身
        world.players[0].team = 0;
        world.players[1].team = 0;
        world.players[2].team = 1;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].hp = Fix64::from_num(50.0);
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO); // 180 < 500 内
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(40.0);
        world.players[2].pos = Vec2::new(d60(-3.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let (hp1, hp2) = (world.players[1].hp, world.players[2].hp);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S021, None)), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        // 队友：+5（cX/2=10/2）回血 + 60 移速 buff
        assert!(near(world.players[1].hp, 45.0, 0.1), "队友应回血 5（40→45），实际 {:?}", world.players[1].hp);
        assert!(world.players[1].has_buff(BuffKind::FlatSpeed(60.0)), "队友应有 +60 平加移速 buff（098c gR(hR+60)）");
        // 自己：只有自伤 10（50→40），不自奶
        assert!(near(world.players[0].hp, 40.0, 0.1), "自己不应被治疗（40），实际 {:?}", world.players[0].hp);
        // 敌人受伤
        assert!(world.players[2].hp < hp2, "敌人应被虔诚伤害");
        let _ = hp1;
    }

    /// S017 致残（缠绕）：命中后目标被 Tied（禁施法/禁移动）。
    /// 098c `eC` 只调 `yc`（禁锢）——**无任何直接伤害**（此前误加 KI 伤害，已删）。
    #[test]
    fn s017_cripple_ties_target() {
        let mut world = World::new(2, 960);
        world.obstacles.clear();
        world.base_regen = 0.0; // 屏蔽回血，验证无伤害
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut tied = false;
        for _ in 0..90 {
            world.step(none.clone(), dt);
            if world.players[1].tied() { tied = true; }
        }
        assert!((world.players[1].hp - hp1).abs() < 1e-6, "098c S017 命中无直接伤害（eC 只禁锢），实际 {:?} -> {:?}", hp1, world.players[1].hp);
        assert!(tied, "命中后目标应被残废（Tied）");
    }

    /// S017 缠绕 AoE（098c `eC`）：`xi>0` 时命中点半径 `170√(1+.3xi)` 内非友军全部被禁锢（直中目标除外）。
    #[test]
    fn s017_cripple_xi_aoe_hits_nearby_enemies() {
        let mut world = World::new(3, 1305);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].mastery[1] = 3; // xi（范围精通）> 0 → 开启 AoE
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(d60(4.6), Fix64::ZERO);
        world.players[2].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(); 3];
        let mut aoe_tied = false;
        for _ in 0..90 {
            world.step(none.clone(), dt);
            if world.players[2].tied() { aoe_tied = true; }
        }
        assert!(world.players[1].tied(), "直中目标应被禁锢");
        assert!(aoe_tied, "xi>0 时邻近敌人也应被 AoE 禁锢");
    }

    /// S019 锁链：命中后目标被拉向施法者（位移朝施法者）+ 短暂 Tied。
    #[test]
    fn s019_chain_pulls_target_toward_caster() {
        let mut world = World::new(2, 961);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人在 +x 方向 480 处；命中后应被拉向 -x（施法者方向）
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let x_before = world.players[1].pos.x;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..90 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].pos.x < x_before, "锁链应把目标拉向施法者（-x），实际 {:?}", world.players[1].pos.x);
    }

    /// S019 锁链：命中后落地为持久 Tether，逐帧对绑定目标施加**每秒**伤害（文档 `0.2+0.1×L` 每秒）。
    /// 验证「链子必须对链住的对象施加伤害」且为持续型（非单发直伤）。
    #[test]
    fn s019_chain_damages_bound_target_per_second() {
        let mut world = World::new(2, 963);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO); // +x 480 处敌人
        world.players[1].move_target = None;
        let hp_before = world.players[1].hp.to_num::<f64>();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 早期几帧：Tether 刚生成，伤害尚未累积
        for _ in 0..4 {
            world.step(none.clone(), dt);
        }
        let hp_early = world.players[1].hp.to_num::<f64>();
        // 持续整段（Tether 寿命 0.5s ≈ 30 帧）
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        let hp_after = world.players[1].hp.to_num::<f64>();
        assert!(hp_after < hp_before, "锁链应对绑定目标持续掉血，{} -> {}", hp_before, hp_after);
        assert!(hp_after < hp_early, "锁链伤害应逐帧累积（非单发），{} -> {}", hp_early, hp_after);
    }

    /// 锁链本体伤害 = `.2×Yr / 0.18s`（098c `hI(.2×Yr)` 于 `if je`；`je` 每 6×0.03s=0.18s）。
    /// 逐帧按 `dps×dt` 累积，0.5s 应 ≈ `.2/0.18 × 0.5`。
    #[test]
    fn tether_body_dps_matches_jass() {
        let mut w = World::new(2, 7403);
        w.obstacles.clear();
        w.sandbox = true;
        w.configure_regen(0.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(Fix64::from_num(300.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Tether {
                owner: 0,
                anchor: TetherAnchor::Player(1),
                damage_per_sec: Fix64::from_num(0.2 / 0.18),
                beam_dps: Fix64::ZERO,
                pull: TetherPull::None,
                remaining: None,
                beam: false,
                red: false,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        let hp0 = w.players[1].hp.to_num::<f64>();
        for _ in 0..30 {
            // 固定位置：300 > 89，避免被拉近而断链。
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(Fix64::from_num(300.0), Fix64::ZERO);
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        let dealt = hp0 - w.players[1].hp.to_num::<f64>();
        let expected = (0.2 / 0.18) * 0.5;
        assert!((dealt - expected).abs() < 0.02, "tether dps 实测 {dealt} != 期望 {expected}");
    }

    /// 红链 `YI` 切割应是**持续**的（每个 `je`=0.18s 一次），直到 4.5×jn 定时断链——不是只切一下。
    #[test]
    fn chain_beam_cuts_continuously_until_timer_break() {
        let mut w = World::new(3, 7404);
        w.obstacles.clear();
        w.sandbox = true;
        w.configure_regen(0.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].team = 0;
        w.players[1].team = 1;
        w.players[2].team = 1;
        w.obstacles.push(Obstacle {
            id: 0,
            pos: Vec2::new(Fix64::from_num(180.0), Fix64::ZERO),
            radius: Fix64::from_num(40.0),
            hp: 40,
        });
        w.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Tether {
                owner: 0,
                anchor: TetherAnchor::Obstacle(0),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::from_num(5.0),
                pull: TetherPull::None,
                remaining: Some(Fix64::from_num(4.5)),
                beam: true,
                red: true,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        // 敌人坐在 施法者(0)→柱子(180) 的线附近（垂直 20 < 75）。
        let keep = |w: &mut World| {
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(d60(30.0), Fix64::ZERO); // 远离束，避免干扰
            w.players[2].pos = Vec2::new(Fix64::from_num(90.0), Fix64::from_num(20.0));
        };
        keep(&mut w);
        let hp0 = w.players[2].hp.to_num::<f64>();
        for _ in 0..30 {
            keep(&mut w);
            w.step(vec![PlayerInput::default(); 3], dt);
        }
        let d1 = hp0 - w.players[2].hp.to_num::<f64>();
        let hp1 = w.players[2].hp.to_num::<f64>();
        for _ in 0..30 {
            keep(&mut w);
            w.step(vec![PlayerInput::default(); 3], dt);
        }
        let d2 = hp1 - w.players[2].hp.to_num::<f64>();
        assert!(d1 > 0.0 && d2 > 0.0, "切割应持续（两窗口都掉血）：d1={d1} d2={d2}");
        assert!((d1 - d2).abs() < 0.1, "两窗口应相近：d1={d1} d2={d2}");
    }

    /// S022 镜像分身（C 栏）：施放后生成 2 个跟随施法者的分身，施法者获得 +25 移速与
    /// 「否决锁链和负面效果」免疫；分身周期射出火球造成伤害；持续时间（4s）结束后分身消失。
    #[test]
    fn s022_mirror_spawns_clones_casts_fireball_and_expires() {
        let mut world = World::new(2, 964);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO); // +x 480 处敌人
        world.players[1].move_target = None;
        let hp_before = world.players[1].hp.to_num::<f64>();

        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S022, None)), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );

        // 1) 生成 2 个非实体分身
        let clones = world
            .projectiles
            .iter()
            .filter(|pr| matches!(pr.kind, ProjectileKind::Clone { .. }))
            .count();
        assert_eq!(clones, 2, "应生成 2 个镜像分身，实际 {}", clones);

        // 2) 施法者获得 +25 移速与镜像免疫
        assert!(world.players[0].has_buff(BuffKind::Mirror), "施法者应获得镜像免疫 buff");
        assert!(
            world.players[0].buff_value(BuffKind::Speed(1.0)) > 1.0,
            "施法者应获得 +25 移速，实际倍率 {}",
            world.players[0].buff_value(BuffKind::Speed(1.0))
        );

        // 3) 分身周期射出火球并造成伤害
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut fireball_seen = false;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|pr| matches!(pr.kind, ProjectileKind::W098b { .. })) {
                fireball_seen = true;
            }
        }
        assert!(fireball_seen, "分身应周期射出火球");
        let hp_after = world.players[1].hp.to_num::<f64>();
        assert!(hp_after < hp_before, "分身火球应对敌人造成伤害，{} -> {}", hp_before, hp_after);

        // 4) 镜像免疫：期间施加束缚应被否决
        world.players[0].add_buff(BuffKind::Tied, 2.0);
        assert!(!world.players[0].has_buff(BuffKind::Tied), "镜像期间应否决束缚（Tied）");

        // 5) 持续时间结束后分身消失
        for _ in 0..200 {
            world.step(none.clone(), dt);
        }
        let clones_left = world
            .projectiles
            .iter()
            .filter(|pr| matches!(pr.kind, ProjectileKind::Clone { .. }))
            .count();
        assert_eq!(clones_left, 0, "持续时间结束后分身应消失，实际 {}", clones_left);
    }

    /// S018 引力：施放后场上出现吸拉场，附近敌人被拉近。
    #[test]
    fn s018_gravity_zone_pulls_enemy() {
        let mut world = World::new(2, 962);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人在场心 (360,0) 半径 200 内（距场心 120），应被吸向场心
        world.players[1].pos = Vec2::new(d60(6.0), d60(2.0));
        world.players[1].move_target = None;
        let dist_before = (world.players[1].pos - Vec2::new(d60(6.0), Fix64::ZERO)).length();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut gravity_seen = false;
        for _ in 0..180 {
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|pr| matches!(pr.kind, ProjectileKind::Gravity { .. })) {
                gravity_seen = true;
            }
        }
        assert!(gravity_seen, "施放后场上应出现引力场弹体");
        let dist_after = (world.players[1].pos - Vec2::new(d60(6.0), Fix64::ZERO)).length();
        assert!(dist_after < dist_before, "引力场应把附近敌人吸向场心，{} -> {}", dist_before, dist_after);
    }

    /// S018 引力·黑洞（A 形态）：范围内敌人持续扣血（098c `hc`：每 tick `0.1+0.2×等级`，换算为 DPS）。
    #[test]
    fn s018_black_hole_damages_enemies_in_field() {
        let mut world = World::new(2, 1010);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        // 敌人原地不动，位于落点场心（240,0）伤害半径 274 内
        world.players[1].pos = Vec2::new(d60(4.0), d60(1.0));
        world.players[1].move_target = None;
        let hp_before = world.players[1].hp.to_num::<f64>();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let hp_after = world.players[1].hp.to_num::<f64>();
        assert!(hp_after < hp_before, "黑洞应每秒扣血（0.3+0.2×L），{} -> {}", hp_before, hp_after);
    }

    /// 文档数值回归：S019 锁链 / S018 引力 A·B 的伤害与回复公式（均按 098c w3a_strings 原斜率）。
    /// 锁链伤害 `0.2+0.2×L`；引力·黑洞伤害 `0.3+0.2×L`；
    /// 引力·力场 每秒伤害 `1+1.25×L`、每秒生命恢复 `(13+3×L)/18`（098c `kc`/`yO`/`oR` 代码真值）。
    /// 其中 L = 升级次数 = level-1（见 `SkillGrowth::stats`）。
    #[test]
    fn doc_s019_s018_growth_matches_doc() {
        let lvl = 3u32;
        let l = (lvl - 1) as f64;
        // S019 chain (A)：098c `hI(.2×Yr)` 在 `if je` 内 → 每 0.18s；存每秒 DPS。
        let d = DefTable::def(SkillId::S019).growth.stats(lvl).damage.to_num::<f64>();
        let k19 = 1.0 / 0.18;
        assert!((d - (0.2 + 0.2 * l) * k19).abs() < 1e-3, "chain dps {d} != {}", (0.2 + 0.2 * l) * k19);
        // S018 gravity blackhole (A)：098c 每 tick 0.1+0.2×L（L1=0.3），受 `je` 门控每 6 tick≈0.18s。
        let d = DefTable::def(SkillId::S018).growth.stats(lvl).damage.to_num::<f64>();
        let k = 1.0 / 0.18;
        assert!((d - (0.3 + 0.2 * l) * k).abs() < 1e-3, "blackhole dps {d} != {}", (0.3 + 0.2 * l) * k);
        // S018 force field (B)：DPS = `1+1.25*L`（098c `kc`/`yO`/`oR`）；奶/s = `(13+3*L)/18`。
        let st = DefTable::def_alt(SkillId::S018).expect("S018 has B form").growth.stats(lvl);
        let lv = lvl as f64;
        let d = st.damage.to_num::<f64>();
        let e = st.extra.to_num::<f64>();
        assert!((d - (1.0 + 1.25 * lv)).abs() < 1e-6, "field dps L{lv} {d} != {}", 1.0 + 1.25 * lv);
        assert!((e - ((13.0 + 3.0 * lv) / 18.0)).abs() < 1e-6, "field hps {e} != {}", (13.0 + 3.0 * lv) / 18.0);
    }

    /// S018 引力·黑洞（A 形态）：范围内敌人持续掉血（098c `hc`：每 tick `0.1+0.2×等级`）。
    #[test]
    fn s018_black_hole_damages_enemy_in_field() {
        let mut world = World::new(2, 1008);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        // 敌人在落点（场心 240,0）伤害半径 274 内且不自行移动
        world.players[1].pos = Vec2::new(d60(4.0), d60(1.0));
        world.players[1].move_target = None;
        // 关掉基础回血，保证测的是黑洞伤害本身。
        world.configure_regen(0.0);
        let hp_before = world.players[1].hp.to_num::<f64>();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        let hp_after = world.players[1].hp.to_num::<f64>();
        assert!(hp_after < hp_before, "黑洞应持续扣血（0.1+0.2×L 每 tick），{hp_before} -> {hp_after}");
    }

    /// S006 时光回溯：施放记锚点 → 受伤+位移 → 3.6s 后闪回锚点并还原 HP。
    #[test]
    fn s006_rewind_restores_position_and_hp() {
        let mut world = World::new(2, 956);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 施法前赋予动量（monentum，098c `Q/S`）。
        world.players[0].cur_vel = Vec2::new(Fix64::from_num(100.0), Fix64::ZERO);
        // 施放回溯（锚点=(0,0), HP=100）
        world.step(vec![PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() }, PlayerInput::default()], dt);
        let snap_vel = world.players[0].rewind.as_ref().expect("施放后应记录锚点").cur_vel;
        // 走远 + 掉血 + 累积张力（mana）+ 新动量 + 减益 + 被链
        world.players[0].hp = Fix64::from_num(40.0);
        world.players[0].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        world.players[0].mana = 100.0; // 窗口内挨打累积的张力（快照=0）
        world.players[0].cur_vel = Vec2::new(Fix64::ZERO, Fix64::from_num(200.0));
        world.players[0].add_buff(crate::player::BuffKind::Tied, 30.0);
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::Tether {
                owner: 1,
                anchor: TetherAnchor::Player(0),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::ZERO,
                pull: TetherPull::TargetToOwner,
                remaining: Some(Fix64::from_num(60.0)),
                beam: false,
                red: false,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 记录回溯完成那一帧的 pos/动量（之后恢复的动量会让玩家继续漂移、并被刹车衰减）。
        let mut rewound = None;
        for _ in 0..240 {
            world.step(none.clone(), dt); // 4s > 3.6s
            if rewound.is_none() && world.players[0].rewind.is_none() {
                rewound = Some((world.players[0].pos, world.players[0].cur_vel));
            }
        }
        assert!(world.players[0].rewind.is_none(), "到点后应清锚点");
        let (rp, rv) = rewound.expect("应在窗口内回溯完成");
        assert!(near(rp.x, 0.0, 1.0) && near(rp.y, 0.0, 1.0), "应闪回锚点，实际 {rp:?}");
        assert_eq!(rv, snap_vel, "应回滚动量 cur_vel");
        assert!(near(world.players[0].hp, 100.0, 0.01), "应还原 HP，实际 {:?}", world.players[0].hp);
        // 098c `RR`：`gn = ee + (.8-.1L)(gn-ee)` → L1 削到 70%。
        assert!((world.players[0].mana - 70.0).abs() < 0.01, "回溯应把张力削到 70%（L1），实际 {}", world.players[0].mana);
        // Dispels link + negative buffs
        assert!(!world.players[0].has_buff(crate::player::BuffKind::Tied), "应清减益（Tied）");
        assert!(
            !world.projectiles.iter().any(|pr| matches!(&pr.kind, ProjectileKind::Tether { anchor, .. } if matches!(anchor, TetherAnchor::Player(a) if *a == 0))),
            "应断掉绑定到回溯者的链"
        );
    }

    #[test]
    fn audit_s006_rewind_delay_scales_with_jn() {
        let mut world = World::new(1, 956);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].item_fx.buff_dur_mult = 1.25;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(vec![PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() }], dt);
        let remaining = world.players[0].rewind.as_ref().expect("rewind should be active").remaining.to_num::<f64>();
        assert!((remaining - (3.6 * 1.25 - dt.to_num::<f64>())).abs() < 0.01, "AUDIT_ORIGINAL_REWIND_DURATION: remaining={remaining}");
    }

    #[test]
    fn s006_rewind_discards_old_move_until_a_new_right_click() {
        let dt = Fix64::from_num(1.0 / 64.0);
        let mut world = World::new(2, 956);
        world.sandbox = true;
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(500));
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..30 {
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        let anchor = world.players[0].rewind.expect("TimeShift must be active");
        let target = Vec2::new(Fix64::from_num(2500), Fix64::ZERO);
        let moving = |fresh| vec![
            PlayerInput { set_target: Some(target), phoenix_order: fresh, ..Default::default() },
            PlayerInput::default(),
        ];
        world.step(moving(true), dt);
        assert_eq!(world.players[0].move_target, Some(target));

        for lethal in [false, true] {
            let mut trial = world.clone();
            if lethal {
                trial.damage_player(0, Fix64::from_num(250), Some(1));
            } else {
                for _ in 0..240 {
                    if trial.players[0].rewind.is_none() {
                        break;
                    }
                    trial.step(moving(false), dt);
                }
            }
            let saved = &trial.players[0];
            assert!(saved.alive && saved.rewind.is_none());
            assert_eq!(saved.pos, anchor.pos);
            assert_eq!(saved.cur_vel, anchor.cur_vel);
            assert!(saved.move_target.is_none(), "rewind must cancel the old target");

            let snapshot = crate::world_ser::world_to_bytes(&trial);
            let mut trial = crate::world_ser::world_from_bytes(&snapshot).expect("restore rewind result");
            for _ in 0..6 {
                trial.step(moving(false), dt);
            }
            assert_eq!(trial.players[0].pos, anchor.pos, "held input must stay canceled");
            trial.step(moving(true), dt);
            assert_eq!(trial.players[0].move_target, Some(target), "a new click at the same point must work");
            trial.step(moving(false), dt);
            assert!(trial.players[0].pos.x > anchor.pos.x);
        }
    }

    #[test]
    fn s006_rewind_dispels_twin_projectile_silence() {
        let dt = Fix64::from_num(1.0 / 64.0);
        let mut world = World::new(2, 956);
        world.configure_shrink(1000.0, 90.0);
        world.obstacles.clear();
        world.ice.clear();
        let victim = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].pos = victim;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
        world.players[0].add_buff(BuffKind::FlatSpeed(40.0), 10.0);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() },
            PlayerInput { cast: Some((SkillId::S017, Some(victim))), ..Default::default() },
        ], dt);
        let fireball = SkillId::S000;
        let idle = vec![PlayerInput::default(); 2];
        for _ in 0..64 {
            if world.players[0].tree_silenced(fireball.tree()) {
                break;
            }
            world.step(idle.clone(), dt);
        }
        let player = &world.players[0];
        let rewind = player.rewind.expect("the real cast must arm TimeShift");
        assert!(player.silenced_trees[fireball.tree().index()] > rewind.remaining);

        for lethal in [false, true] {
            let mut trial = world.clone();
            if lethal {
                trial.damage_player(0, Fix64::from_num(250), Some(1));
            } else {
                let ticks = (rewind.remaining / dt).ceil().to_num::<u32>();
                for _ in 0..ticks {
                    trial.step(idle.clone(), dt);
                }
            }
            let player = &trial.players[0];
            assert!(player.alive && player.rewind.is_none());
            assert!(!player.tree_silenced(fireball.tree()), "silence survived TimeShift (lethal={lethal})");
            assert!(player.has_buff(BuffKind::FlatSpeed(0.0)));
            trial.step(vec![
                PlayerInput { cast: Some((fireball, Some(Vec2::ZERO))), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            assert!(trial.players[0].caster.is_busy());
        }
    }

    #[test]
    fn s006_lethal_charge_contact_triggers_rewind_before_death() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = World::new(2, 956);
        world.configure_mode(2);
        world.obstacles.clear();
        world.ice.clear();
        world.base_regen = 0.0;
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() },
            PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
        ], dt);
        let anchor = world.players[0].rewind.expect("TimeShift was cast");
        assert!(world.players[1].charging && world.players[1].kick.is_some());
        world.players[0].hp = Fix64::ONE;
        world.players[0].pos = world.players[1].pos + Vec2::new(Fix64::ONE, Fix64::ZERO);
        let mut without_rewind = world.clone();
        without_rewind.players[0].rewind = None;
        without_rewind.step(vec![PlayerInput::default(); 2], dt);
        assert!(!without_rewind.players[0].alive);
        assert_eq!(without_rewind.take_kills(), [(1, 0)]);

        world.step(vec![PlayerInput::default(); 2], dt);
        let player = &world.players[0];
        assert!(player.alive, "lethal contact must rewind before recording death");
        assert!(player.rewind.is_none() && player.respawn_at.is_none());
        assert!(player.control.is_none(), "the damage frame's knockback must not replace the anchor's motion");
        assert_eq!((player.pos, player.hp), (anchor.pos, anchor.hp));
        assert!(world.take_deathmatch_deaths().is_empty());
    }

    #[test]
    fn s006_lethal_damage_rewinds_before_death_and_only_once() {
        let mut prepared = World::new(2, 956);
        prepared.configure_mode(2);
        prepared.obstacles.clear();
        prepared.ice.clear();
        prepared.base_regen = 0.0;
        prepared.players[0].pos = Vec2::ZERO;
        prepared.players[1].pos = Vec2::new(Fix64::from_num(300), Fix64::ZERO);
        let dt = Fix64::from_num(1.0 / 60.0);
        prepared.step(vec![PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() }, PlayerInput::default()], dt);
        let anchor = prepared.players[0].rewind.expect("the real cast must arm TimeShift");

        for source in ["hit", "projectile", "explosion", "lightning splash", "lava"] {
            let mut world = prepared.clone();
            let impacted_at = Vec2::new(Fix64::from_num(if source == "lava" { 1800 } else { -120 }), Fix64::ZERO);
            world.players[0].pos = impacted_at;
            world.players[0].hp = Fix64::from_num(0.1);
            let damage = Fix64::from_num(50);
            let radius = Fix64::from_num(100);
            match source {
                "hit" => world.damage_player(0, damage, Some(1)),
                "projectile" => {
                    world.projectiles.push(Projectile {
                        owner: 1,
                        kind: ProjectileKind::Bullet { dir: Vec2::ZERO, speed: Fix64::ZERO, damage, radius, remaining: radius },
                        pos: impacted_at,
                        alive: true,
                    });
                    world.projectiles.push(Projectile {
                        owner: 1,
                        kind: ProjectileKind::Tether {
                            owner: 1, anchor: TetherAnchor::Player(0), damage_per_sec: Fix64::ZERO, beam_dps: Fix64::ZERO,
                            pull: TetherPull::TargetToOwner, remaining: None, beam: false, red: false,
                        },
                        pos: impacted_at,
                        alive: true,
                    });
                    world.step_projectiles(dt, &[]);
                    assert!(!world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })));
                }
                "explosion" => {
                    world.explode_at(impacted_at, 1, radius, damage, Fix64::ZERO, true, DeniedMode::Off, DmgFalloff::None, KbAttn::Fixed);
                }
                "lightning splash" => {
                    world.lightning_splash_damage(impacted_at, 1, damage, radius, 0.2, None);
                }
                _ => world.step(vec![PlayerInput::default(); 2], dt),
            }
            let saved = &world.players[0];
            assert!(saved.alive && saved.rewind.is_none() && saved.respawn_at.is_none(), "{source}");
            assert_eq!((saved.pos, saved.hp), (anchor.pos, anchor.hp), "{source}");
            assert!(world.take_deathmatch_deaths().is_empty(), "{source} cannot award a kill or apply a death penalty");

            world.damage_player(0, Fix64::from_num(250), Some(1));
            assert!(!world.players[0].alive, "the second lethal hit must kill after {source}");
            assert_eq!(world.take_kills(), [(1, 0)]);
        }
    }

    #[test]
    fn audit_s010_state_timer_scales_with_jn() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut mismatches = Vec::new();
        for alt in [false, true] {
            let mut world = World::new(1, 956);
            world.obstacles.clear();
            world.sandbox = true;
            world.players[0].item_fx.buff_dur_mult = 1.25;
            world.players[0].dur_mult = 1.2;
            world.players[0].forms[SkillId::S010.as_u32() as usize] = alt;
            let base = DefTable::def_for(SkillId::S010, alt).stats_at(1).duration.to_num::<f64>();
            world.step(vec![PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() }], dt);
            let player = &world.players[0];
            let actual = player.windwalk_state.to_num::<f64>();
            let expected = base * 1.25 * 1.2 - dt.to_num::<f64>();
            if (actual - expected).abs() >= 0.01 {
                mismatches.push((alt, actual, expected));
            }
            let stealth = player.buffs.iter().find(|buff| matches!(buff.kind, BuffKind::WindwalkStealth))
                .expect("windwalk should have stealth");
            let speed = player.buffs.iter().find(|buff| matches!(buff.kind, BuffKind::WindwalkSpeed(_)))
                .expect("windwalk should have a speed buff");
            assert_eq!(stealth.remaining, player.windwalk_state);
            assert_eq!(speed.remaining, player.windwalk_state);
            if !alt {
                assert_eq!(player.kick.as_ref().expect("charge should have a contact window").remaining, player.windwalk_state);
            }
        }
        assert!(mismatches.is_empty(), "AUDIT_ORIGINAL_WINDWALK_DURATION: (alt, actual, expected): {mismatches:?}");
    }

    #[test]
    #[ignore = "audit: avatar duration multiplier is not applied as source/target jn"]
    fn audit_avatar_debuff_duration_follows_jn_ratio() {
        let mut world = World::new(2, 956);
        world.set_roles(Some(0), &[]);
        let source_jn = world.players[0].jn();
        let target_jn = world.players[1].jn();
        world.players[1].add_debuff(BuffKind::Tied, 10.0, source_jn);
        world.players[0].add_debuff(BuffKind::Tied, 10.0, target_jn);
        let remaining = |player: &Player| player.buffs.iter().find(|b| b.kind == BuffKind::Tied && b.remaining > Fix64::ZERO).unwrap().remaining.to_num::<f64>();
        let actual = [remaining(&world.players[1]), remaining(&world.players[0])];
        let expected = [12.0, 10.0 / 1.2];
        assert!((actual[0] - expected[0]).abs() < 0.01 && (actual[1] - expected[1]).abs() < 0.01, "actual={actual:?}, expected={expected:?}");
    }

    /// S011 闪现：L1 瞬移至多 770。
    #[test]
    fn s011_blink_moves_within_range() {
        let mut world = World::new(1, 957);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 近点：直接到点
        world.step(vec![PlayerInput { cast: Some((SkillId::S011, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() }], dt);
        assert!(near_d(world.players[0].pos.x, 5.0, 0.5), "300 应直接到点，实际 {:?}", world.players[0].pos);
        // 远点（6000）：截断到 770
        world.players[0].pos = Vec2::ZERO;
        world.players[0].caster = crate::skill::Caster::new(); // 清冷却
        world.step(vec![PlayerInput { cast: Some((SkillId::S011, Some(Vec2::new(d60(100.0), Fix64::ZERO)))), ..Default::default() }], dt);
        assert!(near(world.players[0].pos.x, 770.0, 1.0), "超距应截断到 770，实际 {:?}", world.players[0].pos.x);
    }

    /// S012 冲撞：冲刺撞人造成 KI 伤害 + 冲刺位移生效。
    #[test]
    fn s012_dash_keeps_twenty_percent_velocity_after_end() {
        let mut world = World::new(2, 961);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(50.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut seen = false;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            if seen && world.players[0].control.is_none() {
                break;
            }
            seen |= world.players[0].control.is_some();
        }
        assert!(seen, "dash should start");
        let len = world.players[0].cur_vel.length().to_num::<f64>();
        assert!(
            len > 240.0 && len < 280.0,
            "098c CR keeps 20% of 1300/s (~260/s), got {len}"
        );
    }

    #[test]
    fn s012_dash_stops_near_clicked_distance() {
        let mut world = World::new(2, 960);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(50.0), Fix64::ZERO); // far away: no hit-stop
        world.players[1].move_target = None;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        let x = world.players[0].pos.x.to_num::<f64>();
        assert!(
            x > 280.0 && x < 360.0,
            "dash to 300 should stop near 300 without the 098c +3 tick tail, got {x}"
        );
    }

    #[test]
    fn s012_dash_cancels_knockback_velocity() {
        let mut world = World::new(2, 959);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].kb_vel = Vec2::new(Fix64::from_num(-600.0), Fix64::ZERO);
        world.players[1].pos = Vec2::new(d60(50.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(20.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt);
            if world.players[0].control.is_some() {
                break;
            }
        }
        let kb = world.players[0].kb_vel;
        assert!(kb == Vec2::ZERO, "dash must replace old knockback (our constant control has no .96 decay), got {kb:?}");
    }

    #[test]
    fn s012_dash_charges_and_kicks() {
        let mut world = World::new(2, 958);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 300 处的敌人
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt); // 300/1300 ≈ 0.23s 冲到
        }
        assert!(world.players[1].hp < hp1, "冲撞应撞到敌人造成伤害（L1 简化 5.4），hp {hp1} -> {}", world.players[1].hp);
        assert!(world.players[0].pos.x > d60(3.0), "施法者应冲向目标，实际 x={:?}", world.players[0].pos.x);
    }

    /// S012 冲撞：命中后施法者急停（098c BA，war3map_pretty.j:3771），不再继续冲过目标。
    #[test]
    fn s012_dash_stops_caster_on_hit() {
        let mut world = World::new(2, 9581);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 300 处的敌人
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 20 帧 ≈ 0.33s；1300/s 约 0.23s（14 帧）撞上，命中后应立刻停住。
        for _ in 0..20 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].control.is_none(), "命中后应清除强制位移（098c BA 急停）");
        assert!(world.players[0].cur_vel == Vec2::ZERO, "098c BA 命中后 Q=0，不应保留余速");
        assert!(world.players[0].pos.x < d60(5.0), "应停在敌人前方而非冲过目标，x={:?}", world.players[0].pos.x);
    }

    /// S012 冲撞：接触击退随**受击者精通**缩放（098c mI 的 Hn = 每级 -2.5%）。
    /// 两世界同招同距，仅受击者精通级数不同 → 击退位移按比例递减。
    /// 注：Hn 是精通减免，与法抗无关（属性系统删除后已无 spell_factor）。
    #[test]
    fn s012_dash_knockback_scales_with_mastery() {
        let setup = |mastery: [u8; 3]| -> Fix64 {
            let mut world = World::new(2, 9582);
            world.obstacles.clear();
            world.sandbox = true;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            world.players[1].move_target = None;
            world.players[1].mastery = mastery; // 受击者精通（lf=和）
            world.step(vec![
                PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            let none = vec![PlayerInput::default(), PlayerInput::default()];
            for _ in 0..25 {
                world.step(none.clone(), dt);
            }
            world.players[1].pos.x // 被击退后的 x
        };
        let x0 = setup([0, 0, 0]); // lf=0 → 无减免
        let x4 = setup([2, 2, 0]); // lf=4 → -10%
        // 起始 x=300(=d60(5.0))；精通越高击退越弱，位移越小。
        let d0 = x0 - d60(5.0);
        let d4 = x4 - d60(5.0);
        assert!(d0 > Fix64::ZERO, "无精通目标应被击退，d0={:?}", d0);
        assert!(d4 < d0, "4 级精通的击退应弱于 0 级，d4={:?} d0={:?}", d4, d0);
        // 4 级 → ×0.9（容差 10%）
        assert!((d4 - d0 * Fix64::from_num(0.9)).abs() < d0 * Fix64::from_num(0.1),
            "4 级精通击退应≈×0.9，d4={:?} d0={:?}", d4, d0);
    }

    /// S012 冲撞：燃烧冲刺期间为**硬体 `Hr`**（`AB` 6123），撞柱**不反弹**
    /// （`WA`：`if not Hr then cO=cO*(1+xv) else cO=0`），只被位置分离推出——不退回。
    #[test]
    fn s012_dash_does_not_bounce_off_obstacle() {
        let mut world = World::new(2, 9584);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 远处放敌人，避免途中撞到而误触发急停分支。
        world.players[1].pos = Vec2::new(d60(20.0), Fix64::ZERO);
        world.players[1].move_target = None;
        // x=5m 处放半径 0.5m 的障碍，挡住 +x 冲撞路径。
        let obs_r = 30.0;
        world.obstacles.push(Obstacle::new(Vec2::new(d60(5.0), Fix64::ZERO), obs_r));
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut bounced = false;
        let mut max_x = Fix64::ZERO;
        for _ in 0..40 {
            world.step(none.clone(), dt);
            max_x = max_x.max(world.players[0].pos.x);
            if let Some(c) = world.players[0].control.as_ref() {
                if c.vel.x < Fix64::ZERO {
                    bounced = true;
                }
            }
        }
        // 应停在障碍前（pos.x ≈ 障碍中心 - 障碍半径 - 玩家半径）。
        let contact_limit = d60(5.0) - Fix64::from_num(obs_r) - world.players[0].radius;
        assert!(max_x <= contact_limit + Fix64::from_num(3.0),
            "不应钻入障碍，max_x={:?} 上限={:?}", max_x, contact_limit);
        assert!(!bounced, "燃烧冲刺（硬体 Hr）撞柱不应反弹（速度不应反向）");
        // 不退回：最终应停在柱面附近，而不是被弹回。
        assert!(world.players[0].pos.x > contact_limit - Fix64::from_num(30.0),
            "硬体不应被弹回，pos.x={:?}", world.players[0].pos.x);
    }

    /// S012 冲撞：**斜撞**障碍 → 法向轴半速反弹、切向保留（098c 逐轴 `-Q*xv`），
    /// 而不是像旧实现那样整体清掉强制位移（`control=None`）或清零停死。
    #[test]
    fn s012_dash_slides_along_obstacle_at_angle() {
        let mut world = World::new(2, 4242);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人在远处，避免途中碰人。
        world.players[1].pos = Vec2::new(d60(30.0), d60(30.0));
        world.players[1].move_target = None;
        // x=2m 处半径 0.5m 的障碍，法向为 +x。
        let obs = Vec2::new(d60(2.0), Fix64::ZERO);
        world.obstacles.push(Obstacle::new(obs, 30.0));
        // 斜向强制位移：x 快、y 慢 → 撞上后应保留 y 分量沿墙滑行。
        world.players[0].push(
            Vec2::new(Fix64::from_num(1300.0), Fix64::from_num(400.0)),
            1.0,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        let p = &world.players[0];
        // 未钻入障碍（圆心距 >= 双方半径之和 - 容差）
        let sep = (p.pos - obs).length();
        let min_sep = Fix64::from_num(30.0) + p.radius;
        assert!(
            sep >= min_sep - Fix64::from_num(2.0),
            "不应钻入障碍：圆心距={:?} 需>={:?}",
            sep,
            min_sep
        );
        assert!(
            p.pos.y > Fix64::from_num(20.0),
            "斜撞应沿墙滑行（保留切向），y={:?}",
            p.pos.y
        );
        assert!(p.control.is_some(), "沿墙滑行时强制位移不应被整体清掉");
    }

    /// S013A 移形换位（098c `MB`）：**弹体**命中敌人 → 双方互换位置，弹体销毁。
    #[test]
    fn s013_swap_exchanges_with_enemy() {
        let mut world = World::new(2, 959);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S013, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        // 弹体飞行（1700/s，300 距离 ≈ 18 帧）后命中 → 换位。
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        assert!(near_d(world.players[0].pos.x, 5.0, 1.0), "施法者应换到敌人位置，实际 {:?}", world.players[0].pos);
        assert!(near_d(world.players[1].pos.x, 0.0, 1.0), "敌人应被换到施法者原位置，实际 {:?}", world.players[1].pos);
        assert!(
            !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })),
            "命中后换位弹体应销毁"
        );
    }

    /// 移动中施法：应**停止移动并开始施法**（098c 施法前先下 stop order）。
    #[test]
    fn cast_while_moving_stops_movement_and_starts_cast() {
        let mut world = World::new(2, 20260912);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = Some(Vec2::new(d60(10.0), Fix64::ZERO));
        // 同帧：既有移动目标（电平量重发），又下达施法（S001 天罚为自身 nova，无需点目标）
        world.step(vec![
            PlayerInput {
                set_target: Some(Vec2::new(d60(10.0), Fix64::ZERO)),
                cast: Some((SkillId::S001, None)),
                ..Default::default()
            },
            PlayerInput::default(),
        ], dt);
        assert!(world.players[0].caster.is_busy(), "移动中施法应立即开始施法");
        assert!(world.players[0].move_target.is_none(), "施法应清除移动目标（停下）");
    }

    /// S002 闪电：瞬发射线立即伤害（无前摇等待弹体），写 lightning_visual，KI 击退。
    #[test]
    fn s002_lightning_bolt_hits_instantly() {
        let mut world = World::new(2, 953);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 300 < 射程 600
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S002, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        // 施法帧即结算（execute_effects 在 step 内同步跑）。
        assert!(world.players[1].hp < hp1, "闪电应瞬发命中（L1 伤 7），hp {hp1} -> {}", world.players[1].hp);
        assert!(hp1 - world.players[1].hp >= Fix64::from_num(6.9), "直伤≈7（容差含全局回血漂移）");
        assert!(!world.lightning_visual.is_empty(), "应写 lightning_visual 供 client 画线");
        assert!(world.players[1].pos.x > d60(5.0), "闪电应击退敌人");
    }

    #[test]
    fn s002_lightning_aims_from_caster_center_for_near_and_far_clicks() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for (aim_x, hit_slot) in [(10, 1), (-10, 2), (100, 1), (-100, 2), (0, 1)] {
            let mut world = World::new(3, 953);
            world.obstacles.clear();
            world.ice.clear();
            world.configure_regen(0.0);
            for (player, x) in world.players.iter_mut().zip([0, 150, -150]) {
                player.pos = Vec2::new(Fix64::from_num(x), Fix64::ZERO);
                player.move_target = None;
            }
            let caster_radius = world.players[0].radius;
            let aim = Vec2::new(Fix64::from_num(aim_x), Fix64::ZERO);
            let mut inputs = vec![PlayerInput::default(); 3];
            inputs[0].cast = Some((SkillId::S002, Some(aim)));

            world.step(inputs, dt);

            let other_slot = 3 - hit_slot;
            assert_eq!(world.damage_matrix[0][hit_slot], Fix64::from_num(7), "aim={aim_x}");
            assert_eq!(world.damage_matrix[0][other_slot], Fix64::ZERO, "aim={aim_x}");
            let [(from, to, _)] = world.lightning_visual.as_slice() else {
                panic!("expected one lightning segment, aim={aim_x}");
            };
            if hit_slot == 1 {
                assert_eq!(from.x, caster_radius, "aim={aim_x}");
                assert!(to.x > from.x, "aim={aim_x}");
            } else {
                assert_eq!(from.x, -caster_radius, "aim={aim_x}");
                assert!(to.x < from.x, "aim={aim_x}");
            }
        }
    }

    #[test]
    fn s002_lightning_stops_at_neutral_pillar_and_splashes_once_with_mastery() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut base = World::new(3, 953);
        base.obstacles.clear();
        base.ice.clear();
        base.configure_regen(0.0);
        base.players[0].pos = Vec2::ZERO;
        base.players[1].pos = pos(350, 0);
        base.players[2].pos = pos(140, 100);
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[0].cast = Some((SkillId::S002, Some(pos(500, 0))));

        let mut unobstructed = base.clone();
        unobstructed.step(inputs.clone(), dt);
        assert_eq!(unobstructed.damage_matrix[0][1], Fix64::from_num(7));

        let pillar = Obstacle::new(pos(180, 0), 40.0);
        base.obstacles.push(pillar);
        for mastery in [0, 1] {
            let mut world = base.clone();
            world.players[0].mastery[1] = mastery;

            world.step(inputs.clone(), dt);

            let [(_, end, _)] = world.lightning_visual.as_slice() else {
                panic!("a neutral pillar should terminate a single lightning segment");
            };
            assert_eq!(*end, pos(140, 0));
            assert_eq!(world.obstacles[0].hp, pillar.hp);
            assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
            let splashes = world.combat_events.iter().filter(|event| {
                matches!(event, CombatEvent::Splash { pos: center, .. } if *center == *end)
            }).count();
            assert_eq!(splashes, usize::from(mastery));
            let bystander_damage = base.players[2].hp - world.players[2].hp;
            assert_eq!(world.damage_matrix[0][2], bystander_damage);
            assert_eq!(bystander_damage > Fix64::ZERO, mastery > 0);
        }
    }

    /// S008 陨石：直飞命中（或到期）触发 200 半径 AoE 爆炸——旁边玩家被波及。
    #[test]
    fn s008_meteor_blast_hits_nearby_players() {
        let mut world = World::new(3, 954);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 直线上两个敌人：8m 与 10m；陨石飞向 **9m**（两敌之间）后爆炸，均在半径 210（≈3.5m）内。
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(10.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S008, Some(Vec2::new(d60(9.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..150 {
            world.step(none.clone(), dt); // 速度 400 → 900 距离需 ~2.25s
        }
        assert!(world.players[1].hp < hp1, "爆炸应波及 8m 处敌人");
        assert!(world.players[2].hp < hp2, "爆炸半径 210（≈3.5m）应波及 10m 处敌人");
    }

    /// S008 陨石 `oB` 遍历的是**小写 `kv`（全对象表）**（`nv==1 or Dv or fv`）⇒ **也砸可摧毁柱**
    /// （`mI`→`hI` 对 `Dv` 转 `FI`）。此前我方 `explode_at` 只扫玩家 → 砸不到柱。
    #[test]
    fn s008_meteor_blast_damages_pillar() {
        let mut world = World::new(2, 1306);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(20.0), Fix64::ZERO); // 远离爆炸（无干扰）
        world.players[1].move_target = None;
        // 柱子在落点（含半径 40），血量充足（L1 伤害 12+2=14，不破）
        world.obstacles.push(Obstacle { id: 0, pos: Vec2::new(d60(9.0), Fix64::ZERO), radius: Fix64::from_num(40.0), hp: 400 });
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S008, Some(Vec2::new(d60(9.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..150 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.obstacles.iter().any(|o| o.hp < 400),
            "陨石爆炸应砸伤柱（098c oB 遍历全对象表）；当前 {:?}",
            world.obstacles.iter().map(|o| o.hp).collect::<Vec<_>>()
        );
    }

    /// S015A 流射（098c `Xc`）：速度 `$4B0*.03`=**1200/s**、射程 `1000*(1+.1ei)`、半径 22。
    /// （旧值 speed 700 / 射程 360 系占位，与 098b/098c 均不符）
    #[test]
    fn s015a_stream_speed_and_range_match_098c() {
        let mut world = World::new(2, 1307);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S015, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt); // 过前摇 + 发几发
        }
        let (mut max_speed, mut max_rem) = (0.0f64, 0.0f64);
        let mut found = false;
        for p in &world.projectiles {
            if let ProjectileKind::Bullet { speed, remaining, .. } = &p.kind {
                found = true;
                max_speed = max_speed.max(speed.to_num::<f64>());
                max_rem = max_rem.max(remaining.to_num::<f64>()); // 最新弹剩余最多
            }
        }
        assert!(found, "流射应生成 Bullet");
        assert!((max_speed - 1200.0).abs() < 1e-3, "流射速度应 1200/s（098c Xc），实际 {max_speed}");
        // `remaining` 是递减后的剩余距离；最新弹剩余 ≈ 射程。旧占位射程 360 → 最大剩余 ≤360。
        assert!(max_rem > 700.0, "流射射程应 ~1000（1+.1ei）（旧占位 360），最大剩余 {max_rem}");
    }

    /// S016 弹跳弹：两敌布阵——第一跳全额 6、跳向第二敌 ×0.75×Gn1.1≈4.95（`gv` 衰减，非 tooltip 的 20%）。
    #[test]
    fn s016_bounce_jumps_with_decay() {
        let mut world = World::new(3, 955);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        world.sandbox = true; // 衰减击退位移 ~1335 会把人推出 1200 场地，排除出界掉血干扰
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 因 098c `Fc` **不排除 owner**（弹体可回飞施法者），本测试要保证“第二跳目标是敌2”：
        //   · 施法者在原点；两敌都放在 **14m=840**（< 单跳射程 900，首跳可在 `ev` 内命中）；
        //   · 敌2 放在命中点垂直 3m 处 ⇒ 首跳后弹体（在敌1处）离敌2(180) 比离 owner(840) 近；
        //   · 首跳击退把敌1 沿 +x 推远 → 不会重新靠近第二跳路径。
        world.players[1].pos = Vec2::new(d60(14.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(14.0), d60(3.0));
        world.players[2].move_target = None;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(14.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 3];
        // 只跑 ~1.2s：包住「首跳命中敌1（~0.86s）+ 第二跳命中敌2（~1.07s）」，
        // **不能跑长**——098c 弹体命中即续命、会在敌1/敌2/owner 间持续 ping-pong，
        // 跑久会让同一目标多次命中使差异断言失效。
        for _ in 0..72 {
            world.step(none.clone(), dt);
        }
        let d1 = (hp1 - world.players[1].hp).to_num::<f64>();
        let d2 = (hp2 - world.players[2].hp).to_num::<f64>();
        assert!((d1 - 6.0).abs() < 0.3, "第一跳应全额 6，实际 {d1}");
        // 098c A 形态（`gc`）：`set gv[nr]=.75*gv[nr]` → 衰减 **×0.75**（**不是** tooltip 写的 20%）；
        // 再乘施法者 Gn=1.1（首次命中后成长）→ 第二跳 = 6×0.75×1.1 ≈ 4.95。
        assert!((d2 - 6.0 * 0.75 * 1.1).abs() < 0.3, "第二跳应 ×0.75×Gn1.1≈4.95，实际 {d2}");
        // 注：098c `Fc` **不排除 owner** 且无硬计数 ⇒ 只要每跳在 `ev` 内命中，弹体会在两敌（乃至 owner）间持续
        //   ping-pong；**不再**断言“寿命耗尽即消失”（旧断言基于错误前提，已废）。回弹 owner 由两人局测试覆盖。
    }

    /// 098c `Fc` 复核：重定向只排除上一跳受害者（`gX!=Fv[nr]`），**不排除 owner**（英雄 `FR` 带 `Nv=true`，
    /// 碰撞过滤同 owner 需 `bv[gX] and nv[fA]==1` **且** `Nv[gX] and Nv[fA]`）⇒
    /// 两人局命中唯一敌人后，弹体应回飞向施法者自己（同队不伤，仅弹跳）。
    #[test]
    fn s016_bounce_first_hop_can_return_to_caster() {
        let mut world = World::new(2, 0x601b);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut returned = false;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Bounce, vel, .. } => vel.x < Fix64::ZERO,
                _ => false,
            }) {
                returned = true;
                break;
            }
        }
        assert!(returned, "弹体应在命中唯一敌人后回飞向施法者（098c Fc 不排除 owner）");
    }

    /// 098c `gc` 复核：弹体回弹到**施法者自己**后——不伤（同队）、但 `gv` 仍衰减 ×0.75、
    /// 然后 `Fc` 重新瞄准最近的敌人（施法者作“中继”）→ 弹体再飞向敌人。
    #[test]
    fn s016_bounce_caster_hit_decays_and_reaims_at_enemy() {
        let mut world = World::new(2, 0x601c);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp_caster = world.players[0].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let (mut saw_neg, mut reaim_pos, mut min_gx) = (false, false, f64::INFINITY);
        for _ in 0..240 {
            world.step(none.clone(), dt);
            if let Some((gx, vx)) = world.projectiles.iter().find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Bounce, gx, vel, .. } => {
                    Some((gx.to_num::<f64>(), vel.x.to_num::<f64>()))
                }
                _ => None,
            }) {
                min_gx = min_gx.min(gx);
                if vx < 0.0 {
                    saw_neg = true;
                }
                if saw_neg && vx > 0.0 {
                    reaim_pos = true;
                }
            }
        }
        let d0 = (hp_caster - world.players[0].hp).to_num::<f64>();
        assert!(d0.abs() < 0.01, "施法者被自己弹体命中不应受伤，实际 {d0}");
        assert!(saw_neg && reaim_pos, "弹体应先回飞施法者、再重新矄准敌人（relay）");
        assert!(
            min_gx < 6.0 * 0.75 * 0.99,
            "弹到施法者也算一跳 ⇒ gv 应再衰减一次（应 <4.5），实际 min={min_gx}"
        );
    }

    /// 098c S016 A **不逐帧制导**（`Gc` 只设 `hv`/`Jv`、**无 `jv`**）：即使弹体带 `chase`，
    /// 也应**纯弹道直飞**（速度不变）。曾错把它当成 `mb`（那是 S003 的 `fi`；`fi`≠`Fi`）加了制导，已删。
    #[test]
    fn s016_bounce_flies_ballistic_no_homing() {
        let mut world = World::new(2, 1304);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(Fix64::ZERO, d60(5.0)); // +y
        world.players[1].move_target = None;
        // 手动注入一枚朝 +x、追踪玩家 1 的弹跳弹。
        world.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Bounce,
                vel: Vec2::new(Fix64::from_num(900.0), Fix64::ZERO),
                speed: Fix64::from_num(900.0),
                radius: Fix64::from_num(38.0),
                remaining: Fix64::from_num(5.0),
                life: Fix64::from_num(5.0),
                gx: Fix64::from_num(6.0),
                pillar_dmg: Fix64::from_num(6.0),
                kb_ji: Fix64::from_num(1.15),
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                out_dist: Fix64::ZERO,
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::from_num(6.0),
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::ReflectTransfer,
                direct_dmg: None,
                chase: Some(1),
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        let vel = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Bounce, vel, .. } => Some(vel),
                _ => None,
            })
            .expect("弹跳弹应仍在场");
        assert_eq!(
            vel,
            Vec2::new(Fix64::from_num(900.0), Fix64::ZERO),
            "S016 A 不应制导（应保持 +x 900），实际 {vel:?}"
        );
    }

    /// R7 复核①：S016A 射程包含时间精通 ei（098c `Gc`: `ev=(750+150L)*(1+.1*ei)/900`）。
    #[test]
    fn s016_bounce_a_range_scales_with_time_mastery() {
        let life_at = |ei: u8| -> f64 {
            let mut world = World::new(2, 0x6016);
            world.obstacles.clear();
            world.sandbox = true;
            world.base_regen = 0.0;
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[0].mastery[2] = ei; // R00Y 时间精通
            world.players[1].pos = Vec2::new(Fix64::ZERO, d60(30.0));
            world.players[1].move_target = None;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.step(
                vec![
                    PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(20.0), Fix64::ZERO)))), ..Default::default() },
                    PlayerInput::default(),
                ],
                dt,
            );
            world
                .projectiles
                .iter()
                .find_map(|p| match p.kind {
                    ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Bounce, life, .. } => {
                        Some(life.to_num::<f64>())
                    }
                    _ => None,
                })
                .expect("应生成弹跳弹")
        };
        let l0 = life_at(0);
        let l6 = life_at(6);
        assert!((l0 - 1.0).abs() < 1e-3, "ei=0 时 L1 单跳寿命应 900/900=1.0，实际 {l0}");
        assert!((l6 - 1.6).abs() < 1e-3, "ei=6 时应 ×(1+.1*6)=1.6，实际 {l6}");
    }

    /// R7 复核⑥：弹跳弹首跳后撞到**队友**只弹跳、不伤害（098c `gc` 仅异队才 `mI`）。
    #[test]
    fn s016_bounce_no_friendly_fire_after_first_bounce() {
        let mut world = World::new(3, 0x6017);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        // 队伍：0 与 2 同队；1 为敌。
        world.players[0].team = 0;
        world.players[1].team = 1;
        world.players[2].team = 0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌 1 在 +x（第一跳，仅敌人可被首跳选中）；队友 2 离命中点更近（第二跳目标）。
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(5.0), d60(3.0));
        world.players[2].move_target = None;
        let hp_enemy = world.players[1].hp;
        let hp_ally = world.players[2].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 3];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        let d_enemy = (hp_enemy - world.players[1].hp).to_num::<f64>();
        let d_ally = (hp_ally - world.players[2].hp).to_num::<f64>();
        assert!(d_enemy > 5.0, "敌人应受首跳伤害，实际 {d_enemy}");
        assert!(d_ally.abs() < 0.01, "队友不应被弹跳弹误伤，实际 {d_ally}");
    }

    /// 复核⑦：S016 伤害地板应为 `0.2×初始伤害`（098c 地板作用于 `gv` 乘子），而非固定 0.2。
    #[test]
    fn s016_bounce_damage_floor_is_fraction_of_base() {
        let mut world = World::new(3, 0x601a);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(0.5), Fix64::ZERO); // 贴脸，首帧即命中
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(0.5), d60(3.0)); // 第二目标，保证重定向后存活
        world.players[2].move_target = None;
        // 注入 gx 已很低（0.5）的弹跳弹；blast_dmg=6.0（= 初始伤害）⇒ 地板应 = 0.2×6 = 1.2。
        let mut p = inject_bounce(None, 900.0);
        if let ProjectileKind::W098b { gx, .. } = &mut p.kind {
            *gx = Fix64::from_num(0.5);
        }
        world.projectiles.push(p);
        world.step(vec![PlayerInput::default(); 3], dt);
        let gx = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Bounce, gx, .. } => Some(gx.to_num::<f64>()),
                _ => None,
            })
            .expect("弹跳弹应仍在场");
        assert!(gx >= 1.19, "地板应 = 0.2×6.0 = 1.2，实际 {gx}");
        assert!(gx < 1.3, "不应超过地板值，实际 {gx}");
    }

    #[test]
    fn s016_bounce_at_damage_floor_keeps_knockback_in_both_lifetime_branches() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for (remaining_before_step, deals_damage) in [(1.0, false), (0.75, true)] {
            let mut world = World::new(2, 0x601a);
            world.obstacles.clear();
            world.sandbox = true;
            world.configure_regen(0.0);
            world.players[0].pos = Vec2::ZERO;
            world.players[1].pos = Vec2::new(Fix64::from_num(62), Fix64::ZERO);
            let hp = world.players[1].hp;
            let floor = Fix64::from_num(6) * Fix64::from_num(0.2);
            let mut bounce = inject_bounce(None, 900.0);
            if let ProjectileKind::W098b { gx, remaining, .. } = &mut bounce.kind {
                *gx = floor;
                *remaining = Fix64::from_num(remaining_before_step);
            }
            world.projectiles.push(bounce);

            world.step(vec![PlayerInput::default(); 2], dt);

            let damage = if deals_damage { floor } else { Fix64::ZERO };
            assert_eq!(world.players[1].hp, hp - damage);
            assert_eq!(world.damage_matrix[0][1], damage);
            assert!(world.players[1].kb_vel.x > Fix64::ZERO);
        }
    }

    /// 造一枚朝 +x、追踪 `chase` 的弹跳弹（供制导单测用）。
    fn inject_bounce(chase: Option<u32>, vel_x: f64) -> Projectile {
        Projectile {
            owner: 0,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Bounce,
                vel: Vec2::new(Fix64::from_num(vel_x), Fix64::ZERO),
                speed: Fix64::from_num(900.0),
                radius: Fix64::from_num(38.0),
                remaining: Fix64::from_num(10.0),
                life: Fix64::from_num(10.0),
                gx: Fix64::from_num(6.0),
                pillar_dmg: Fix64::from_num(6.0),
                kb_ji: Fix64::from_num(1.15),
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                out_dist: Fix64::ZERO,
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::from_num(6.0),
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::ReflectTransfer,
                direct_dmg: None,
                chase,
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::ZERO,
            alive: true,
        }
    }

    fn inject_homing(target: Option<u32>, vel_x: f64) -> Projectile {
        Projectile {
            owner: 0,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Homing,
                vel: Vec2::new(Fix64::from_num(vel_x), Fix64::ZERO),
                speed: Fix64::from_num(900.0),
                radius: Fix64::from_num(38.0),
                remaining: Fix64::from_num(10.0),
                life: Fix64::from_num(10.0),
                gx: Fix64::from_num(6.0),
                pillar_dmg: Fix64::from_num(6.0),
                kb_ji: Fix64::from_num(1.15),
                ignite: None,
                blast: None,
                target,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                out_dist: Fix64::ZERO,
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::from_num(6.0),
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::ReflectTransfer,
                direct_dmg: None,
                chase: None,
                col_mask: W098B_COL_ALL,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::ZERO,
            alive: true,
        }
    }

    /// R7 复核④（S016+S003 共享）：逐帧制导稳态速度应趋近 **1000/s**（098c `mb` 的 `$3E8*.03`），非 900。
    #[test]
    fn w098b_steer_speed_converges_to_1000() {
        let mut world = World::new(2, 0x6018);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        // owner 远离注入点，避免弹体首帧“自撞”（S003 命中集含 owner）。
        world.players[0].pos = Vec2::new(Fix64::from_num(-1000.0), Fix64::ZERO);
        world.players[0].move_target = None;
        // 敌人放在很远处（避免命中），弹体沿 +x 追踪它。
        world.players[1].pos = Vec2::new(Fix64::from_num(8000.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.projectiles.push(inject_homing(Some(1), 900.0));
        let none = vec![PlayerInput::default(); 2];
        for _ in 0..180 {
            world.step(none.clone(), dt);
        }
        let speed = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Homing, vel, .. } => Some(vel.length().to_num::<f64>()),
                _ => None,
            })
            .expect("追踪弹应仍在场");
        assert!((speed - 1000.0).abs() < 5.0, "制导稳态应趋近 1000/s，实际 {speed}");
    }

    /// R7 复核⑤（S016+S003 共享）：制导目标死亡后，应在 **700** 内重找最近敌方继续追（098c `Mb`）。
    #[test]
    fn w098b_steer_refinds_nearest_enemy_when_target_dies() {
        let mut world = World::new(3, 0x6019);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(Fix64::from_num(-1000.0), Fix64::ZERO);
        world.players[0].move_target = None;
        // 玩家 1：存活敌方，位于 +y（700 内）；玩家 2：已死（原 chase 目标）。
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(300.0));
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].alive = false;
        world.projectiles.push(inject_homing(Some(2), 900.0));
        world.step(vec![PlayerInput::default(); 3], dt);
        let (target, vy) = world
            .projectiles
            .iter()
            .find_map(|p| match p.kind {
                ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Homing, target, vel, .. } => {
                    Some((target, vel.y.to_num::<f64>()))
                }
                _ => None,
            })
            .expect("追踪弹应仍在场");
        assert_eq!(target, Some(1), "应重找到存活敌方玩家 1");
        assert!(vy > 0.0, "速度应转向 +y 的新目标，实际 vy={vy}");
    }

    #[test]
    fn t3_jump_decays_damage() {
        let mut world = World::new(3, 71);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        for i in 1..3 {
            world.players[i].pos = Vec2::new(Fix64::from_num(3.0 + i as f64), Fix64::ZERO);
        }
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::T3Fast, Some(Vec2::new(Fix64::from_num(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ];
        for _ in 0..90 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "跳弹应命中敌人1");
        assert!(world.players[2].hp < hp2, "跳弹应链到敌人2");
    }

    #[test]
    fn t2_volley_and_sweep_spawn_many() {
        // T2b 扇面齐射：一次喷出 4 发
        let mut w1 = World::new(1, 72);
        let dt = Fix64::from_num(1.0 / 60.0);
        w1.players[0].pos = Vec2::ZERO;
        w1.step(vec![PlayerInput { cast: Some((SkillId::T2Volley, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)))), ..Default::default() }], dt);
        let none = vec![PlayerInput::default()];
        for _ in 0..20 {
            w1.step(none.clone(), dt);
        }
        let bullets = w1.projectiles.iter().filter(|pr| matches!(pr.kind, ProjectileKind::Bullet { .. })).count();
        assert!(bullets >= 4, "扇面齐射应喷出 4 发，实际 {}", bullets);

        // T2 扇扫连射：随时间依次发射，统计峰值弹数
        let mut w2 = World::new(1, 73);
        w2.players[0].pos = Vec2::ZERO;
        w2.step(vec![PlayerInput { cast: Some((SkillId::T2Shot, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)))), ..Default::default() }], dt);
        let mut peak = 0usize;
        for _ in 0..90 {
            w2.step(none.clone(), dt);
            peak = peak.max(w2.projectiles.iter().filter(|pr| matches!(pr.kind, ProjectileKind::Bullet { .. })).count());
        }
        assert!(peak >= 2, "扇扫连射应先后发射多发自爆弹，峰值 {}", peak);
        // 全部发完后清空发射状态
        assert!(w2.players[0].sweep.is_none(), "发射完应清空扇扫状态");
    }

    #[test]
    fn t3b_bonus_chain_accumulates_damage() {
        let mut world = World::new(2, 74);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO);
        // 只施放一次，随后空输入推进（否则每帧重施放会不断重置冷却）
        world.step(vec![
            PlayerInput { cast: Some((SkillId::T3Fast2, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].damageplus > 0.0, "蓄力跳弹命中应累计额外伤害");
        // 回返镖应已飞回施法者并刷新其技能冷却（可立即再发）
        let cd = world.players[0].caster.cooldown_remaining(crate::skill::SkillId::T3Fast2);
        assert!(cd <= Fix64::ZERO, "回返镖到家应刷新蓄力跳弹冷却");
    }

    #[test]
    fn y1_tether_pulls_and_dots() {
        let mut world = World::new(2, 80);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        // 施放蓝线回拉，点击在敌人附近锁定它
        world.step(vec![
            PlayerInput { cast: Some((SkillId::Y1BlueLine, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "回拉线应持续掉血");
        // 敌人应被拉近施法者
        let dist = (world.players[1].pos - world.players[0].pos).length().to_num::<f64>();
        assert!(dist < 7.5 * 60.0, "回拉线应把敌人拉向施法者，实际距离 {}", dist);
    }

    #[test]
    fn y2_pushshot_damages_enemy() {
        let mut world = World::new(2, 81);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        let input = vec![
            PlayerInput { cast: Some((SkillId::Y2Delay, Some(Vec2::new(Fix64::from_num(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        for _ in 0..50 {
            world.step(input.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "撞击迟缓弹应命中造成伤害");
        // 命中后应把敌人沿弹-目标方向推离施法者
        assert!(world.players[1].pos.x > Fix64::from_num(3.0), "撞击迟缓弹应把敌人推离");
    }

    #[test]
    fn y2b_bind_line_binds_enemy() {
        let mut world = World::new(2, 82);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::Y2Suite, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].tied(), "束缚线应把线上敌人束缚（禁施法）");
    }

    #[test]
    fn y3b_star_zone_heals_owner_and_hurts_enemy() {
        let mut world = World::new(2, 83);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].hp = Fix64::from_num(40.0);
        world.players[1].pos = Vec2::new(Fix64::from_num(2.0), Fix64::ZERO); // 与星域重叠
        let hp0 = world.players[0].hp;
        let hp1 = world.players[1].hp;
        // 星域放在 (1,0) 附近覆盖敌人且为施法者回血
        world.step(vec![
            PlayerInput { cast: Some((SkillId::Y3Zone2, Some(Vec2::new(Fix64::from_num(1.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].hp < hp1, "星域应让范围内的敌人掉血");
        assert!(world.players[0].hp > hp0, "星域应给施法者回血");
    }

    /// 收缩参数可配（房间设置 6 `wo`）：`configure_shrink` 改变每环时长后，
    /// **同样的时间**内缩得更多/更少；延迟也按 √存活 缩放（098c `wo*√sn`）。
    #[test]
    fn shrink_rate_follows_room_setting() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut fast = World::new(1, 77);
        let mut slow = World::new(1, 77);
        fast.obstacles.clear();
        slow.obstacles.clear();
        fast.configure_shrink(0.0, 9.0); // 总时长 9s → 快
        slow.configure_shrink(0.0, 90.0); // 总时长 90s → 慢

        let r0 = fast.arena_radius;
        for _ in 0..120 {
            fast.step(vec![PlayerInput::default()], dt);
            slow.step(vec![PlayerInput::default()], dt);
        }
        let d_fast = (r0 - fast.arena_radius).to_num::<f64>();
        let d_slow = (r0 - slow.arena_radius).to_num::<f64>();
        assert!(d_fast > d_slow * 5.0, "总时长 9s 应比 90s 快约 10 倍（{d_fast:.2} vs {d_slow:.2}）");

        // 延迟同样生效：给一个很长延迟 + 长环时长 → 延迟内完全不缩
        let mut delayed = World::new(1, 77);
        delayed.obstacles.clear();
        delayed.configure_shrink(5.0, 90.0);
        let before = delayed.arena_radius;
        for _ in 0..60 {
            delayed.step(vec![PlayerInput::default()], dt);
        }
        assert_eq!(delayed.arena_radius, before, "延迟期内不应收缩");
    }

    #[test]
    fn arena_shrinks_to_zero() {
        let mut world = World::new(1, 92);
        let dt = Fix64::from_num(1.0 / 60.0);
        // 1 人局：9 环×64=576 初始半径；首延迟 10s + 连续收缩 90s → ≈100s = 6000 帧。
        assert!((world.arena_radius.to_num::<f64>() - 576.0).abs() < 1.0, "1 人局初始半径应 576（9 环×64）");
        assert_eq!(Balance::start_radius_for(2) as i64, 640, "2 人场应 640（用户验证：直径 20 术士）");
        let none = vec![PlayerInput::default()];
        for _ in 0..7000 {
            world.step(none.clone(), dt);
        }
        assert!(world.arena_radius <= Fix64::from_num(0.01), "场地应缩到 0，实际 {:?}", world.arena_radius);
    }

    /// 缩圈连续化（U3）：首延迟后连续收缩（任意 1s 窗口内都有缩小），总时长不变。
    #[test]
    fn shrink_is_continuous_after_delay() {
        let mut world = World::new(2, 92);
        let dt = Fix64::from_num(1.0 / 60.0);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let r0 = world.arena_radius.to_num::<f64>();
        // 首个间隔（10×√2≈14.1s）：不收缩
        for _ in 0..840 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.arena_radius.to_num::<f64>(), r0, "首延迟内不收缩");
        // 之后连续收缩：2 人局总时长 90s、参考半径 640 → 速率 ≈ 640/90 ≈ 7.1 码/s
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let dropped = r0 - world.arena_radius.to_num::<f64>();
        assert!(dropped > 5.0 && dropped < 10.0, "连续收缩每秒 ≈7.1 码，实际 {dropped}");
    }



    /// HUD/alert getters must mirror `shrink_timer`; they do not mutate state or affect snapshots.
    #[test]
    fn shrink_remaining_reflects_timer_and_active_state() {
        let mut world = World::new(2, 93);
        world.shrink_timer = Fix64::from_num(4.5);
        assert!((world.shrink_remaining_secs() - 4.5).abs() < 1e-6);
        assert!(!world.shrink_is_active());
        world.shrink_timer = Fix64::ZERO;
        assert_eq!(world.shrink_remaining_secs(), 0.0);
        assert!(world.shrink_is_active());
        world.arena_radius = Fix64::ZERO;
        assert!(!world.shrink_is_active());
    }

    #[test]
    fn projectile_kill_is_recorded_in_kills_and_eliminated_order() {
        // 回归 P3：被弹体/爆炸击杀曾因 step-7 死亡结算循环 `if !alive { continue }`
        // 跳过而永不记账，导致击杀金币全不发、名次奖励发错人。
        let mut world = World::new(2, 91);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(1.0); // 一击致命（用 S000 火球打死）
        let input = vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(Fix64::from_num(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ];
        let mut guard = 0;
        while world.players[1].alive && guard < 120 {
            world.step(input.clone(), dt);
            guard += 1;
        }
        assert!(!world.players[1].alive, "玩家1 应被爆炸弹击杀");
        // 击杀记账应非空，且记录为 (击杀者=玩家0, 受害者=玩家1)
        assert!(!world.kills_this_round.is_empty(), "击杀应被记账（原 bug：空）");
        assert!(world.kills_this_round.contains(&(0, 1)), "kills_this_round 应含 (0,1)，实际 {:?}", world.kills_this_round);
        assert!(world.eliminated_order.contains(&1), "eliminated_order 应含玩家1，实际 {:?}", world.eliminated_order);
        // placement 冠军应为存活者（玩家0）
        assert_eq!(world.placement()[0], 0, "冠军应是存活者玩家0");
    }

    #[test]
    fn cmd_at_reads_queue_in_order() {
        // 表现层用 `cmd_at` 按序读取 shift 队列（索引 0 = 队头）。
        let mut w = World::new(1, 3);
        w.players[0].cmd_clear();
        w.players[0].cmd_push(Cmd::Move(Vec2::new(d60(1.0), Fix64::ZERO)));
        w.players[0].cmd_push(Cmd::Cast(SkillId::Rock, None));
        assert!(matches!(w.players[0].cmd_at(0), Some(Cmd::Move(_))));
        assert!(matches!(w.players[0].cmd_at(1), Some(Cmd::Cast(..))));
        assert!(w.players[0].cmd_at(2).is_none(), "越界返回 None");
    }

    #[test]
    fn shift_queue_move_then_move() {
        let mut world = World::new(1, 100);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 在同一帧批量压入两条移动指令：先到 (4,0)，再到 (8,0)
        world.step(vec![PlayerInput { queued: vec![
            Cmd::Move(Vec2::new(Fix64::from_num(4.0), Fix64::ZERO)),
            Cmd::Move(Vec2::new(Fix64::from_num(8.0), Fix64::ZERO)),
        ], ..Default::default() }], dt);
        let none = vec![PlayerInput::default()];
        // 跑足够久让两条移动都走完
        for _ in 0..300 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].cmd_empty(), "指令应全部执行完");
        assert!(near(world.players[0].pos.x, 8.0, 0.5), "应先到 4 再到 8，实际 {:?}", world.players[0].pos);
    }

    #[test]
    fn shift_queue_move_then_cast() {
        let mut world = World::new(2, 101);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        // 压入：先移动到 (3,0)，再朝 (6,0) 施放掷弹(Rock)（war3 尺度布阵，碰撞 32 下不初始重叠）
        world.step(vec![
            PlayerInput { queued: vec![Cmd::Move(Vec2::new(d60(3.0), Fix64::ZERO))], ..Default::default() },
            PlayerInput::default(),
        ], dt);
        world.step(vec![
            PlayerInput { queued: vec![Cmd::Cast(SkillId::Rock, Some(Vec2::new(d60(6.0), Fix64::ZERO)))], ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..240 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].cmd_empty(), "指令应全部执行完");
        assert!(world.players[1].hp < hp1, "队列里的施法指令应真正施放并生效");
    }

    #[test]
    fn clear_queue_signal_empties_world_queue() {
        let mut world = World::new(1, 103);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 同一帧排两条移动：第一条立即 pop 转成 move_target 执行，第二条留在队列等待。
        world.step(vec![PlayerInput {
            queued: vec![
                Cmd::Move(Vec2::new(Fix64::from_num(4.0), Fix64::ZERO)),
                Cmd::Move(Vec2::new(Fix64::from_num(8.0), Fix64::ZERO)),
            ],
            ..Default::default()
        }], dt);
        assert_eq!(world.players[0].cmd_len, 1, "第一条已执行，队列应剩第二条");
        // 玩家仍在朝 4 走（move_target 未到达）时清队列 → 未执行的第二条被清掉。
        world.step(vec![PlayerInput { clear_queue: true, ..Default::default() }], dt);
        assert!(world.players[0].cmd_empty(), "clear_queue 应清掉队列里未执行的移动");
        // 跑足够久：第二条（到 8）已被清除，玩家不应再走向 8。
        let none = vec![PlayerInput::default()];
        for _ in 0..300 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].pos.x.to_num::<f64>() < 7.0,
            "clear_queue 应阻止第二条移动执行，实际 x={:?}",
            world.players[0].pos
        );
    }

    #[test]
    fn direct_cast_replaces_windup_only_after_validation() {
        use crate::skill::CastPhase;

        let mut world = World::new(2, 104);
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
        let step = |world: &mut World, cast| {
            world.step(vec![PlayerInput { cast, ..Default::default() }, PlayerInput::default()], dt);
        };

        step(&mut world, Some((SkillId::S001, None)));
        step(&mut world, Some((SkillId::S000, None)));
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Windup { id: SkillId::S001, .. }));
        step(&mut world, Some((SkillId::S000, Some(target))));
        let caster = &world.players[0].caster;
        assert!(matches!(caster.phase(), CastPhase::Recovery { id: SkillId::S000, .. }));
        assert!(caster.cooldown_remaining(SkillId::S000) > Fix64::ZERO);
        assert_eq!(caster.cooldown_remaining(SkillId::S001), Fix64::ZERO);
        assert_eq!(world.projectiles.len(), 1);

        step(&mut world, Some((SkillId::S001, None)));
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Recovery { id: SkillId::S000, .. }));
    }

    #[test]
    fn rejected_cast_preserves_queue_and_accepted_cast_replaces_old_orders() {
        use crate::skill::CastPhase;

        let mut world = World::new(2, 104);
        let dt = Fix64::from_num(1.0 / 60.0);
        let old_move = Cmd::Move(Vec2::new(Fix64::from_num(200), Fix64::ZERO));
        let new_move = Cmd::Move(Vec2::new(Fix64::ZERO, Fix64::from_num(220)));
        world.players[0].cmd_push(old_move);
        let input = |cast, queued| vec![PlayerInput { cast, queued, ..Default::default() }, PlayerInput::default()];
        world.step(input(Some((SkillId::S001, None)), vec![old_move]), dt);
        assert_eq!(world.players[0].cmd_len, 1);
        let fireball = SkillId::S000;
        let target = Some(Vec2::new(Fix64::from_num(200), Fix64::ZERO));
        world.players[0].silenced_trees[fireball.tree().index()] = Fix64::ONE;
        world.step(input(Some((fireball, target)), vec![]), dt);
        assert_eq!(world.players[0].cmd_peek(), Some(old_move));
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Windup { id: SkillId::S001, .. }));

        world.players[0].silenced_trees[fireball.tree().index()] = Fix64::ZERO;
        world.step(input(Some((fireball, target)), vec![new_move]), dt);
        assert_eq!(world.players[0].cmd_len, 1);
        assert_eq!(world.players[0].cmd_peek(), Some(new_move));
        assert_eq!(world.players[0].caster.cooldown_remaining(SkillId::S001), Fix64::ZERO);
    }

    #[test]
    fn queued_skill_waits_for_existing_cast() {
        use crate::skill::CastPhase;

        let mut world = World::new(2, 104);
        world.players[0].pos = Vec2::ZERO;
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        world.step(vec![
            PlayerInput { queued: vec![Cmd::Cast(SkillId::S000, Some(target))], ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Windup { id: SkillId::S001, .. }));
        for _ in 0..60 {
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        let caster = &world.players[0].caster;
        assert!(caster.cooldown_remaining(SkillId::S001) > Fix64::ZERO);
        assert!(caster.cooldown_remaining(SkillId::S000) > Fix64::ZERO);
    }

    #[test]
    fn stop_and_direct_move_cancel_smiting_on_its_release_frame() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
        for move_order in [false, true] {
            let mut world = World::new(1, 104);
            world.players[0].pos = Vec2::ZERO;
            world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }], dt);
            loop {
                match world.players[0].caster.phase() {
                    crate::skill::CastPhase::Windup { remaining, .. } if remaining > dt => {
                        world.step(vec![PlayerInput::default()], dt);
                    }
                    crate::skill::CastPhase::Windup { .. } => break,
                    phase => panic!("expected S001 windup, got {phase:?}"),
                }
            }
            world.step(vec![PlayerInput {
                clear_queue: true,
                stop_move: !move_order,
                phoenix_order: move_order,
                set_target: move_order.then_some(target),
                ..Default::default()
            }], dt);
            let p = &world.players[0];
            assert_eq!(p.caster.phase(), crate::skill::CastPhase::Idle);
            assert_eq!(p.caster.cooldown_remaining(SkillId::S001), Fix64::ZERO);
            assert_eq!(p.move_target, move_order.then_some(target));
        }
    }

    #[test]
    fn held_target_and_queued_move_preserve_windup_and_stop_after_release_keeps_cooldown() {
        let mut world = World::new(1, 104);
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
        world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }], dt);
        for input in [
            PlayerInput { set_target: Some(target), ..Default::default() },
            PlayerInput { queued: vec![Cmd::Move(target)], phoenix_order: true, ..Default::default() },
        ] {
            world.step(vec![input], dt);
            assert!(matches!(world.players[0].caster.phase(), crate::skill::CastPhase::Windup { .. }));
        }
        for _ in 0..60 {
            if world.players[0].caster.cooldown_remaining(SkillId::S001) > Fix64::ZERO { break; }
            world.step(vec![PlayerInput::default()], dt);
        }
        let cooldown = world.players[0].caster.cooldown_remaining(SkillId::S001);
        assert!(cooldown > dt);
        world.step(vec![PlayerInput { stop_move: true, clear_queue: true, ..Default::default() }], dt);
        assert_eq!(world.players[0].caster.cooldown_remaining(SkillId::S001), cooldown - dt);
        assert!(matches!(world.players[0].caster.phase(), crate::skill::CastPhase::Recovery { .. }));
    }

    #[test]
    fn stop_move_clears_move_target_in_world() {
        let mut world = World::new(1, 104);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        // 让玩家朝远处移动
        world.step(vec![PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(50.0), Fix64::ZERO)), ..Default::default() }], dt);
        // 几帧后 stop_move 应清掉 move_target
        let none = vec![PlayerInput::default()];
        for _ in 0..6 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].move_target.is_some(), "移动中应有目标");
        world.step(vec![PlayerInput { stop_move: true, ..Default::default() }], dt);
        assert!(world.players[0].move_target.is_none(), "stop_move 应清除 move_target");
    }

    #[test]
    fn s_clears_command_queue() {
        // S 清空队列：压入几条指令后手动清空
        let mut p = crate::player::Player::new(0, Vec2::ZERO, Fix64::ONE);
        p.cmd_push(Cmd::Move(Vec2::new(Fix64::ONE, Fix64::ZERO)));
        p.cmd_push(Cmd::Cast(SkillId::Boost, None));
        assert_eq!(p.cmd_len, 2);
        p.cmd_clear();
        assert!(p.cmd_empty());
    }

    /// 试验场（sandbox）：不缩圈、round_over 恒 false（供单机技能试验场“不秒结束”）。
    #[test]
    fn sandbox_never_ends_and_no_shrink() {
        let dt = Fix64::from_num(1.0 / 60.0);
        // 正常模式：1 个玩家会立即 round_over。
        let normal = World::new(1, 7);
        assert!(normal.round_over(), "仅 1 玩家时默认对局视为结束");
        // sandbox：1 玩家也永不结束、不缩圈。
        let mut sw = World::new(1, 7);
        sw.sandbox = true;
        let start_r = sw.arena_radius;
        let none = vec![PlayerInput::default()];
        for _ in 0..120 {
            sw.step(none.clone(), dt);
        }
        assert!(!sw.round_over(), "sandbox 永不判结束");
        assert_eq!(sw.arena_radius, start_r, "sandbox 不缩圈");
    }

    // ===== B1 精通系统（098c kf，D12.3） =====

    /// 生命精通 vi：伤害吸血 +8%/级（098c L3299 HX×0.08×vi），任何伤害生效。
    #[test]
    fn mastery_vi_lifesteal_per_level() {
        let mut world = World::new(2, 981);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(50.0);
        world.players[1].mastery[0] = 2; // 生命精通 2 级 → 吸血 16%
        world.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::TestLightning, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..20 {
            if world.players[1].hp > Fix64::from_num(50.0) { break; }
            world.step(none.clone(), dt);
        }
        let healed = (world.players[1].hp - Fix64::from_num(50.0)).to_num::<f64>();
        // 闪电 10 伤 × 16% = 1.6
        assert!((healed - 1.6).abs() < 0.25, "2 级生命精通应吸血 16%×10=1.6，实际 {healed}");
    }

    /// 时间精通 ei：弹体寿命缩放（火球系 +15%/级）——射程随之变长。
    #[test]
    fn mastery_ei_extends_projectile_life() {
        let mut world = World::new(1, 982);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        world.players[0].mastery[2] = 2; // 时间精通 2 级 → 火球寿命 ×1.3
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(20.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let life = world
            .projectiles
            .iter()
            .find_map(|pr| match pr.kind {
                ProjectileKind::W098b { life, .. } => Some(life.to_num::<f64>()),
                _ => None,
            })
            .expect("应有火球弹体");
        assert!((life - 1.2).abs() < 1e-3, "2 级时间精通火球寿命应 1.0×1.2=1.2s（098c `ev=(1+.1*ei)`），实际 {life}");
    }

    /// 远程精通 xi：xi>0 时火球**被打掉时**（命中/撞柱 → `IA` → `Jv=Xb`）在命中点 AoE，
    /// 半径 `160×(1+.12xi)`、衰减地板 `0.15xi`；**自然到寿不炸**（098c `Gv=Ei=Rb` 只销毁）。
    #[test]
    fn mastery_xi_gives_fireball_ground_blast_on_hit_only() {
        let dt = Fix64::from_num(1.0 / 60.0);
        // 场景：施法者在 (-600,0)，向 +x 射；直中叶 1（180,0 处），旁观者 2 在 (300,180)
        // （距命中点 ≈190 < 半径 160×1.12≈179？ —— 取 xi=2 使半径 160×1.24≈198）。
        let mut world = World::new(3, 983);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].mastery[1] = 2; // 远程精通 2 级 → 半径 198、地板 0.3
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO); // 直中目标（300）
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(d60(5.0), d60(1.5)); // 旁观者：命中点侧向 ~150（<198）
        world.players[2].move_target = None;
        let hp1 = world.players[1].hp;
        let hp2 = world.players[2].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(30.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let d1 = (hp1 - world.players[1].hp).to_num::<f64>();
        let d2 = (hp2 - world.players[2].hp).to_num::<f64>();
        // 098c：`ib` 命中后把直击者加入 `Iv` 位集 → `Xb` 的 `SI`→`pI` **跳过直击者** ⇒
        // 直中目标只吃**直伤**（≈7），**不再**叠同点 AoE（旧断言“两份 ≈14”系误读，§21.1）。
        assert!(d1 > 5.0 && d1 < 9.5, "直中目标应只吃直伤（≈7，不含同点 AoE）：{d1}");
        assert!(d2 > 1.0, "旁观者（命中点侧向 180 < 半径 198）应被 AoE 波及：{d2}");
    }

    /// 对照：**无远程精通（xi=0）**时，无 AoE（`Jv=Xb` 里 `if xi>0` 才 `SI`）。
    #[test]
    fn no_xi_means_no_fireball_blast() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = World::new(3, 983);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(d60(5.0), d60(1.5));
        world.players[2].move_target = None;
        let hp2 = world.players[2].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(30.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.players[2].hp, hp2, "xi=0 无 AoE，旁观者不应受伤");
        // 对照的对照：确认弹体确实打中了直中目标（否则上面的“0 伤害”毫无意义）
        assert!(world.players[1].hp < hp2, "xi=0 也应有直伤（证明命中发生）：{:?}", world.players[1].hp);
    }

    /// 击退合成：精通每级 -2.5% 与属性/物品乘法合成（098c kf Hn 公式）。
    #[test]
    fn mastery_kb_reduction_composes_multiplicatively() {
        let mut world = World::new(1, 984);
        let p = &mut world.players[0];
        assert!((p.effective_kb_reduction() - 0.0).abs() < 1e-9, "无属性无精通应为 0");
        p.mastery = [2, 0, 0]; // lf=2 → -5%
        assert!((p.effective_kb_reduction() - 0.05).abs() < 1e-9);
        p.mastery = [3, 3, 3]; // lf=9 → 1-(0.775)=22.5%？(1-0.225)=0.775
        let got = p.effective_kb_reduction();
        assert!((got - 0.225).abs() < 1e-9, "9 级精通应 -22.5%，实际 {got}");
        // 与物品合成：头盔 32% + 精通 22.5% → 1-(0.68×0.775)=47.3%
        p.set_items(&[crate::item::ItemId::Helm3]);
        let got2 = p.effective_kb_reduction();
        assert!((got2 - 0.473).abs() < 1e-9, "物品×精通应乘法合成 47.3%，实际 {got2}");
    }
    // ===== B2 队伍系统（098c cn[]，D13 #18） =====

    /// 同队技能免疫：弹体/nova 只命中异队（nearest_hit/explode_at 团队过滤）。
    #[test]
    fn team_projectile_and_nova_spare_teammates() {
        let mut world = World::new(3, 987);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[1].team = 0; // 队友挡在弹道上
        world.players[2].team = 1; // 敌人在队友身后
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let (hp1, hp2) = (world.players[1].hp, world.players[2].hp);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        assert_eq!(world.players[1].hp, hp1, "同队队友应被火球穿透（免疫）");
        assert!(world.players[2].hp < hp2, "异队敌人应被火球命中");
    }

    /// 天罚 nova 同队免伤 + 队伍回合判定：全活人同队即 round_over。
    #[test]
    fn team_round_over_when_one_side_left() {
        let mut world = World::new(4, 988);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[1].team = 0;
        world.players[2].team = 1;
        world.players[3].team = 1;
        // 施法者归原点；队 1 两人站在其天罚范围内
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[2].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[2].move_target = None;
        world.players[3].pos = Vec2::new(d60(2.0), d60(1.0));
        world.players[3].move_target = None;
        let (hp0, hp1, hp2) = (world.players[0].hp, world.players[1].hp, world.players[2].hp);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(); 4];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        // 施法者吃 FX 自伤 10；同队队友免疫；异队受伤
        assert!(near(world.players[0].hp, hp0.to_num::<f64>() - 10.0, 0.1), "施法者应自伤 10");
        assert_eq!(world.players[1].hp, hp1, "同队队友不应被天罚伤");
        assert!(world.players[2].hp < hp2, "异队应被天罚伤");
        // 队 1 全灭（模拟淘汰）→ 存活全属队 0 → round_over 且胜者为队 0 成员
        for p in world.players.iter_mut().skip(2) {
            p.alive = false;
        }
        assert!(world.round_over(), "存活方仅剩一队应判回合结束");
        let winners = world.round_winners();
        assert_eq!(winners, vec![0, 1], "胜者应为存活队全员");
    }

    // ===== B3 模式系统（098c nn，D13 #1） =====

    /// 当前死亡竞赛实现：死亡 4 秒后满血复活；098c JASS so=$A（10 秒）。
    #[test]
    fn dm_respawns_after_four_seconds() {
        let mut world = World::new(2, 990);
        world.obstacles.clear();
        world.configure_mode(2);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        // 直接处决玩家 1（走 record_death 的 DM 钩子）——用天罚快速杀
        world.players[1].hp = Fix64::from_num(5.0);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..50 {
            world.step(none.clone(), dt);
        }
        assert!(!world.players[1].alive, "5 血应被天罚击杀（4s 内未复活）");
        // 推进到 4s+（240 帧）
        for _ in 0..250 {
            if world.players[1].alive {
                break;
            }
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].alive, "DM 应在 4 秒后复活");
        assert_eq!(world.players[1].hp, world.players[1].max_hp, "复活应满血");
    }

    /// LMS（模式 5）：凶手死亡后，其受害者有机会复活。
    #[test]
    fn lms_killer_death_revives_victims_and_round_detects() {
        let mut world = World::new(3, 991);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        world.configure_mode(5);
        let dt = Fix64::from_num(1.0 / 60.0);
        // 玩家 0/1 已死，凶手都是玩家 2
        world.players[0].alive = false;
        world.players[0].last_hit_by = Some(2);
        world.players[1].alive = false;
        world.players[1].last_hit_by = Some(2);
        world.players[2].alive = true;
        // 凶手存活时，其受害者继续等待。
        world.step(vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()], dt);
        assert!(!world.players[0].alive && !world.players[1].alive, "无凶手死亡时不应复活");
        // 凶手 2 死亡（岩浆/直接标记走 record_death——用 explode 路径简化：直接调用内部不可行，改用出界）
        world.players[2].pos = Vec2::new(d60(100.0), Fix64::ZERO); // 远抛场外
        let inputs3 = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..700 {
            world.step(inputs3.clone(), dt);
            if world.players[2].hp <= Fix64::ZERO {
                break;
            }
        }
        assert!(!world.players[2].alive, "出界应烧死凶手 2");
        // 受害者（被 2 杀的 0/1）应在 3 秒后复活
        for _ in 0..220 {
            if world.players[0].alive {
                break;
            }
            world.step(inputs3.clone(), dt);
        }
        assert!(world.players[0].alive && world.players[1].alive, "凶手死后受害者应复活");
    }

    /// 化身/国王：F 槽施法替换 + 角色 buff（set_roles）。
    #[test]
    fn roles_replace_f_slot_and_apply_buffs() {
        let mut world = World::new(3, 992);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.configure_mode(3);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.set_roles(Some(0), &[]);
        assert_eq!(world.f_override[0], Some(SkillId::S020), "化身 F 应替换为灾变");
        assert!((world.players[0].dmg_taken_mult - 1.0).abs() < 1e-9);
        // 国王：替换虔诚 + 受伤/岩浆 ×0.9
        world.set_roles(None, &[1]);
        assert_eq!(world.f_override[1], Some(SkillId::S021), "国王 F 应替换为虔诚");
        assert!((world.players[1].dmg_taken_mult - 0.9).abs() < 1e-9);
        assert!((world.players[1].lava_taken_mult - 0.9).abs() < 1e-9);
        // 替换后施放 S001 实际执行 S020（灾变三级第一段）：对 250 内敌人造成 12+4×stage
        world.set_roles(Some(0), &[]);
        // 化身独占队 1（098c `cn[FV]=1`），其余人队 0 → 目标须在队 0 才是敌人
        world.players[1].team = 0;
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        let hp1 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..50 {
            world.step(none.clone(), dt);
        }
        let d1 = (hp1 - world.players[1].hp).to_num::<f64>();
        // 化身 Gn ×1.5：灾变 stage0 基础 11、加法衰减 `-d/60`（d=120 → -2）→ (11-2)×1.5 = 13.5
        assert!((d1 - 13.5).abs() < 0.5, "化身灾变 stage0 应 (11-120/60)×Gn1.5=13.5 伤，实际 {d1}");
    }

    /// 化身角色（098c `Bf`）：**独占一队 vs 其余人互为盟友** + 按人数缩放。
    #[test]
    fn avatar_role_teams_and_scaling() {
        let mut world = World::new(4, 1002);
        world.configure_mode(3);
        world.set_roles(Some(2), &[]);
        // 队伍：化身 cn=1，其余 cn=0（互为盟友）
        assert_eq!(world.players[2].team, 1, "化身应独占队 1");
        for i in [0usize, 1, 3] {
            assert_eq!(world.players[i].team, 0, "其余人应为队 0（盟友）");
        }
        let p = &world.players[2];
        // 半径 50；Gn ×1.5；jn ×1.2
        assert!((p.radius.to_num::<f64>() - 50.0).abs() < 1e-6);
        assert!((p.growth - 1.5).abs() < 1e-9);
        assert!((p.dur_mult - 1.2).abs() < 1e-9);
        // In *= (1+n/2) → 回血倍率 3.0；Hn /= (n/1.5) → 角色击退乘子 1.5/4 = 0.375
        assert!((p.role_regen_mult - 3.0).abs() < 1e-9, "回血倍率应 1+4/2=3");
        assert!((p.role_kb_mult - 0.375).abs() < 1e-9, "击退乘子应 1.5/4=0.375");
        // 受击退 = 1 - Hn = 62.5%（无物品/精通时）
        assert!((p.effective_kb_reduction() - 0.625).abs() < 1e-9, "化身应少受击退 62.5%");
        // 国王同样调用 set_roles 时不应改动队伍
        world.set_roles(None, &[0]);
        assert_eq!(world.players[2].team, 1, "非化身轮的队伍保持不变");
        assert!((world.players[0].dmg_taken_mult - 0.9).abs() < 1e-9);
    }

    /// 国王模式：每队随机选王（同种子确定性）；弑王 → 凶手全队 Doom。
    #[test]
    fn king_mode_roll_and_doom() {
        let mut world = World::new(4, 993);
        world.base_regen = 0.0; // 本测试只验证其他机制：屏蔽基础回血漂移
        for (i, p) in world.players.iter_mut().enumerate() {
            p.team = if i < 2 { 0 } else { 1 };
        }
        world.configure_mode(4);
        world.round_number = 2;
        world.roll_roles_for_test();
        // 同 seed 掷两次结果一致
        let kings = world.pending_kings.clone();
        assert_eq!(kings.len(), 2, "两队各一王");
        assert_ne!(kings[0] % 2, kings[1] % 2, "两王应分属两队");
        world.reset_round();
        assert_eq!(world.kings, kings, "reset_round 应应用掷出的王");
        assert_eq!(world.f_override[kings[0] as usize], Some(SkillId::S021));
        // 弑王：队 1 的王被杀 → **王所在队伍（队 1）**存活成员 Doom（098c `AI` nn==4：`In -= 1`）
        let victim = kings.iter().find(|&&k| world.players[k as usize].team == 1).copied().unwrap();
        world.players[victim as usize].last_hit_by = Some(0);
        world.record_death(victim);
        assert_eq!(world.players[victim as usize].doom, 0.0, "死者本身（王）不因自己死亡得 Doom");
        let teammates: Vec<usize> = (0..4).filter(|&i| i != victim as usize && world.players[i].team == 1).collect();
        for &i in &teammates {
            // `In -= 1`（0.1s 刻度）⇒ -10 HP/s，持续 50s（`LO(function II, 50, ...)` 后恢复）
            assert!((world.players[i].doom - 10.0).abs() < 1e-9, "王所在队伍的存活队友应 Doom -10 HP/s");
            assert!(
                (world.players[i].doom_remaining - Fix64::from_num(50.0)).abs() < Fix64::from_num(1e-6),
                "Doom 应持续 50s"
            );
        }
        assert_eq!(world.players[0].doom, 0.0, "凶手（队0）不应得 Doom");
    }

    /// 助攻（098c `AI`/`Jn`）：对死者伤害最高且 >0、非凶手者 = 唯一助攻；凶手/无伤害则无。
    #[test]
    fn assist_is_top_damager_excluding_killer() {
        let mut world = World::new(4, 995);
        // 玩家1 被 0/2/3 都伤过；凶手=0，2 伤害最高 -> 助攻=2
        world.damage_matrix[0][1] = Fix64::from_num(9.0);
        world.damage_matrix[2][1] = Fix64::from_num(20.0);
        world.damage_matrix[3][1] = Fix64::from_num(4.0);
        assert_eq!(world.assist_damager_of(1, 0), Some(2), "助攻应取非凶手的最高伤害者");
        // 只有凶手伤过 -> 无助攻
        world.damage_matrix[2][1] = Fix64::ZERO;
        world.damage_matrix[3][1] = Fix64::ZERO;
        assert_eq!(world.assist_damager_of(1, 0), None, "只有凶手时无助攻");
        // 无任何伤害 -> 无助攻
        world.damage_matrix[0][1] = Fix64::ZERO;
        assert_eq!(world.assist_damager_of(1, 0), None);
    }

    /// 跃退公式含 Gn[攻]×hn[受]：攻方 Gn 越高、受方 hn 越低，击退越大。
    #[test]
    fn knockback_scales_with_attacker_gn_and_victim_hn() {
        // 直接验证公式（同 mana/gx/ji，只变 gn/hn）
        let base = super::warlock_ki_knockback(0.0, Fix64::ONE, Fix64::ONE, 1.0, 1.0);
        let big_gn = super::warlock_ki_knockback(0.0, Fix64::ONE, Fix64::ONE, 2.0, 1.0);
        let low_hn = super::warlock_ki_knockback(0.0, Fix64::ONE, Fix64::ONE, 1.0, 0.5);
        assert!((big_gn - base * Fix64::from_num(2.0)).abs() < Fix64::from_num(1e-6));
        assert!((low_hn - base * Fix64::from_num(0.5)).abs() < Fix64::from_num(1e-6));
    }

    /// 每轮开局 Gn = 0.5（098c XI）。
    #[test]
    fn round_start_gn_is_half() {
        let mut world = World::new(2, 996);
        world.players[0].growth = 3.3;
        world.players[0].reset_state();
        assert!((world.players[0].growth - 0.5).abs() < 1e-9, "重生/轮开局 Gn 应为 0.5");
    }

    /// 化身模式（098c `fI`）：加冕取**累计**伤害积分 `JV` 最大者；化身被杀死时其积分清零。
    #[test]
    fn avatar_rolls_to_top_cumulative_damager_and_resets_on_death() {
        let mut world = World::new(3, 994);
        world.configure_mode(3);
        // 积分在**伤害结算处**累加（见 `damage_player`），此处直接给定累计值：
        // 玩家 1 累计 42、玩家 0 累计 5、玩家 2 为 0
        world.avatar_score[1] = Fix64::from_num(42.0);
        world.avatar_score[0] = Fix64::from_num(5.0);
        world.reset_round();
        assert_eq!(world.avatar, Some(1), "化身应为累计伤害最高者（玩家1）");
        assert!((world.players[1].dmg_taken_mult - 1.0).abs() < 1e-9);
        assert_eq!(world.f_override[1], Some(SkillId::S020), "化身 F 应替换为灾变");
        assert_eq!(world.f_override[0], None, "非化身不应有 F 替换");
        // 加冕后把每个人的「最后伤害者」预设为化身（098c `Bf`：`An[i]=FV`）
        assert_eq!(world.players[0].last_hit_by, Some(1), "环境伤害应记在化身头上");
        assert_eq!(world.players[1].last_hit_by, Some(1), "化身自身的环境死算自杀");

        // 玩家 2 累计反超 → 下轮由玩家 2 加冕；玩家 1 的累计保留不重置
        world.avatar_score[2] = Fix64::from_num(50.0);
        world.reset_round();
        assert_eq!(world.avatar, Some(2), "累计反超者应加冕");
        assert!((world.avatar_score[1] - Fix64::from_num(42.0)).abs() < Fix64::from_num(1e-3));

        // 化身（玩家 2）被杀死 → 其累计清零 → 下一轮由次高的玩家 1 加冕
        world.record_death(2);
        assert!(world.avatar_score[2].abs() < Fix64::from_num(1e-6), "化身死亡应清零其累计积分");
        world.reset_round();
        assert_eq!(world.avatar, Some(1), "化身积分清零后应由次高者加冕");
    }

    /// 累计积分由**实际造成的伤害**驱动（098c `Rn`），环境伤害不计入。
    #[test]
    fn avatar_score_accumulates_from_dealt_damage_only() {
        let mut world = World::new(2, 1004);
        world.configure_mode(3);
        world.base_regen = 0.0;
        world.players[1].hp = Fix64::from_num(100.0);
        world.damage_player(1, Fix64::from_num(7.0), Some(0));
        assert!(
            (world.avatar_score[0] - Fix64::from_num(7.0)).abs() < Fix64::from_num(1e-3),
            "玩家0 应累计 7，实际 {:?}",
            world.avatar_score[0]
        );
        assert!(world.avatar_score[1].abs() < Fix64::from_num(1e-6), "受害者不应累计");
        // 出界（岩浆）伤害不计入积分，但会把一半记进归属矩阵
        world.players[1].pos = Vec2::new(d60(99.0), d60(99.0));
        world.players[1].last_hit_by = Some(0);
        let before = world.avatar_score[0];
        let damage_before_lava = world.damage_matrix[0][1];
        for _ in 0..30 {
            world.step(vec![PlayerInput::default(), PlayerInput::default()], Fix64::from_num(1.0 / 60.0));
        }
        assert!(
            (world.avatar_score[0] - before).abs() < Fix64::from_num(1e-3),
            "环境伤害不应计入化身积分"
        );
        assert!(
            world.damage_matrix[0][1] > damage_before_lava,
            "岩浆伤害的一半应记入归属矩阵（098c `Jn[受][An] += To/2`）"
        );
    }
    // ===== B4 形态切换（098c sC，D13 #7） =====

    /// S012 A 燃烧冲刺撞敌人：命中 + **自伤**（`FX` 不经 Gn）+ 熄灭（098c `CA` 的 `Hr[nr]` 分支）。
    #[test]
    fn s012_burning_dash_self_damage_on_enemy_contact() {
        let mut w = World::new(2, 777);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].team = 0;
        w.players[1].team = 1;
        w.players[0].pos = Vec2::ZERO;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        w.players[1].move_target = None;
        let hp0_before = w.players[0].hp;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut burned = false;
        for _ in 0..120 {
            if w.players[0].burning {
                burned = true;
            }
            if w.players[0].kick.is_none() {
                break;
            }
            w.step(none.clone(), dt);
        }
        assert!(burned, "S012 A 冲刺期间应处于燃烧状态");
        assert!(w.players[0].hp < hp0_before, "燃烧冲刺撞敌人应自伤（FX）");
        assert!(!w.players[0].burning, "命中后应烧尽（熄灭）");
    }

    /// S010 双形态：冲锋（A）=移速 buff+接触踢击；隐身（B）=隐身+较慢移速。
    #[test]
    fn s010_form_a_charge_vs_b_invisibility() {
        let mut world = World::new(1, 996);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        // B 形态（隐身）：Stealth buff + 100 速
        world.players[0].forms[SkillId::S010.as_u32() as usize] = true;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
        ], dt);
        assert!(world.players[0].stealth(), "B 形态应有隐身");
        // A 形态（冲锋）：098c RB 两形态都挂 'Agho' 隐身（w3a_strings.txt:1265
        // 「Wind Walk: Charge - Invisibility」；war3map_pretty.j:5781-5804），故冲锋也隐身，同时有踢击窗口。
        let mut world2 = World::new(1, 996);
        world2.obstacles.clear();
        world2.sandbox = true;
        world2.step(vec![
            PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
        ], dt);
        assert!(world2.players[0].stealth(), "A 形态（冲锋）也应有隐身（098c RB）");
        assert!(world2.players[0].charging, "A 形态应置 `charging`（098c `fr`）");
        assert!(!world.players[0].charging, "B 形态不应置 `charging`");
        assert!(world2.players[0].kick.is_some(), "A 形态应有接触踢击窗口");
        let kick_dmg = world2.players[0].kick.as_ref().unwrap().push_damage.to_num::<f64>();
        assert!((kick_dmg - 5.4).abs() < 0.1, "冲锋踢击伤害应 4.6+0.8L（L1=5.4；斜率 0.8，非 0.2947），实际 {kick_dmg}");
    }

    /// S010A 冲锋的额外 AoE（098c `bA`）**由范围精通门控**：`xi[id]>0` 才以攻方为圆心再放一个 AoE。
    /// 未点精通只有基础接触伤害；点了精通额外 AoE（半径 160×(1+.12xi)、边缘衰减）——对同一目标按距离打折，故**略小于两倍**。
    #[test]
    fn s010_break_strike_requires_range_mastery() {
        let run = |range_mastery: u8| -> Fix64 {
            let mut world = World::new(2, 9591);
            world.obstacles.clear();
            world.sandbox = true;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[1].pos = Vec2::new(d60(1.0), Fix64::ZERO); // 初始未接触
            world.players[1].move_target = None;
            world.players[0].mastery = [0, range_mastery, 0]; // mastery[1] = 远程精通(xi)
            world.step(vec![
                PlayerInput { cast: Some((SkillId::S010, None)), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            // 走进敌人（kick 窗口内必然接触）；命中后 kick 被消耗即退出。
            world.players[0].move_target = Some(world.players[1].pos);
            let none = vec![PlayerInput::default(), PlayerInput::default()];
            for _ in 0..40 {
                if world.players[0].kick.is_none() {
                    break;
                }
                world.step(none.clone(), dt);
            }
            world.players[1].hp
        };
        let hp_no_mastery = run(0);
        let hp_with_mastery = run(1);
        let d_plain = Fix64::from_num(100.0) - hp_no_mastery;
        let d_bonus = Fix64::from_num(100.0) - hp_with_mastery;
        assert!(d_plain > Fix64::ZERO, "无精通也应有基础接触伤害，实际 {:?}", d_plain);
        assert!(d_bonus > d_plain,
            "有范围精通应追加 `bA` AoE：{:?} 应 > {:?}", d_bonus, d_plain);
        // `bA` 是以攻方为圆心的 AoE（半径 160×(1+.12xi)，边缘衰减）：命中同一目标时按距离打折，略小于 2 倍。
        assert!(d_bonus < d_plain * Fix64::from_num(1.99),
            "AoE 对同一目标有距离衰减，应 < 2 倍：{:?} vs {:?}", d_bonus, d_plain);
        assert!(d_bonus > d_plain * Fix64::from_num(1.3),
            "有范围精通应有明显的额外 AoE 伤害：{:?} vs {:?}", d_bonus, d_plain);
    }

    /// S009 双形态：目标（A）到点碎裂出弹片；区域（B）飞行中持续撒侧弹。
    #[test]
    fn s009_form_splitter_target_burst_and_area_emit() {
        // A 形态：朝远处射 → 到点（`DB`）生成 **1 个碎片**（`dB`），碎片再每 0.12s 喷 2 枚小子弹
        let mut world = World::new(1, 997);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S009, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default()];
        let mut max_bullets = 0usize;
        for _ in 0..135 {
            world.step(none.clone(), dt);
            let alive_now = world.projectiles.iter().filter(|p| p.alive && matches!(p.kind, ProjectileKind::W098b { .. })).count();
            max_bullets = max_bullets.max(alive_now);
        }
        assert!(max_bullets >= 4, "目标形态到点应碎裂出多枚弹片（主弹+弹片），窗口内峰值 {max_bullets}");
        // B 形态：区域慢速大弹 + 螺旋侧弹
        let mut world2 = World::new(1, 997);
        world2.obstacles.clear();
        world2.sandbox = true;
        world2.players[0].forms[SkillId::S009.as_u32() as usize] = true;
        world2.players[0].pos = Vec2::ZERO;
        world2.players[0].move_target = None;
        world2.step(vec![
            PlayerInput { cast: Some((SkillId::S009, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default()];
        let mut max_bullets2 = 0usize;
        for _ in 0..40 {
            world2.step(none.clone(), dt);
            let alive_now = world2.projectiles.iter().filter(|p| p.alive && matches!(p.kind, ProjectileKind::W098b { .. })).count();
            max_bullets2 = max_bullets2.max(alive_now);
        }
        assert!(max_bullets2 >= 3, "区域形态应持续撒出侧弹（主弹+侧弹），窗口内峰值 {max_bullets2}");
    }

    /// S009 A 父弹（098c `GB`）：顶部 `Av[+3]=true` + else 支 `Av[+1/+2]=true` ⇒ **三态全开**，
    /// 即**会撞柱**：`hv=FB` 对柱 `mI(nr,Vr,3,1.4)` → 柱 −3 且父弹销毁。
    /// 销毁走 `Jv=Yi=gB` ⇒ **生成 1 个碎片**（098c `gB` 无条件 `dB`；§21.1③）。
    /// （此前台账/实现误作“A 穿柱”与“撞柱无碎片”，均系漏读。）
    #[test]
    fn s009a_parent_collides_with_pillar() {
        let mut world = World::new(2, 0x9001);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(3.0), Fix64::ZERO), 24.0)); // 180
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        let hp0 = world.obstacles[0].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S009, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut seen_fragment = false;
        for _ in 0..60 {
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { s009_role: S009_ROLE_A_FRAGMENT, .. })) {
                seen_fragment = true;
            }
        }
        assert!(seen_fragment, "A 父弹撞柱应生成碎片（098c gB→dB）");
        assert!(
            world.obstacles.first().map(|o| o.hp < hp0).unwrap_or(true),
            "A 父弹撞柱应造成 3 伤害（098c FB `mI(...,3,1.4)`）"
        );
    }

    /// 098c `gB`（S009 A 父弹 `Jv=Yi`）：**命中敌人**（`FB`）也会 `IA→Jv=gB` ⇒ **生成 1 个碎片**
    /// （不仅到点 `DB` 才碎片）；有 `xi` 时还附 `SI(5,.8)` AoE。§21.1③
    #[test]
    fn s009a_parent_hit_spawns_fragment() {
        let mut world = World::new(2, 0x9004);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        let hp1 = world.players[1].hp;
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S009, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut seen_fragment = false;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            if world.projectiles.iter().any(|p| {
                matches!(p.kind, ProjectileKind::W098b { s009_role: S009_ROLE_A_FRAGMENT, .. })
            }) {
                seen_fragment = true;
                break;
            }
        }
        assert!(world.players[1].hp < hp1, "A 父弹应命中敌人（直伤固定 3）");
        assert!(seen_fragment, "命中敌人也应生成碎片（098c gB→dB）");
    }

    /// 098c 生成标志（`Av[+1/+2/+3]`）逐技能核对——见 `SKILL_CODE_AUDIT_098c.md`「生成标志表」。
    /// 把该表变成**可执行约束**，防止 S009/S004/S013 那一类“漏读 `Av`”的误读回归。
    #[test]
    fn w098b_col_mask_matches_098c() {
        use crate::skill::SkillId::*;
        let all = W098B_COL_UNIT | W098B_COL_MISSILE | W098B_COL_OBSTACLE;
        let uo = W098B_COL_UNIT | W098B_COL_OBSTACLE;
        let mo = W098B_COL_MISSILE | W098B_COL_OBSTACLE;
        let t: &[(SkillId, bool, u8, &str)] = &[
            (S000, false, all, "Ab 火球 +1/2/3"),
            (S003, false, all, "Pb 追踪 +1/2/3"),
            (S004, false, uo, "Ub 回旋镖 +1/+3（无 +2）"),
            (S008, true, all, "OB 岩浆 +1/2/3"),
            (S009, false, all, "GB A 父弹 +1/2/3"),
            (S009, true, W098B_COL_OBSTACLE, "GB B 父弹 仅+3"),
            (S013, false, uo, "MB 换位 +1/+3（无 +2）"),
            (S013, true, mo, "pB 搬运 +2/+3（无 +1）"),
            (S014, false, all, "ac 汲取 A +1/2/3"),
            (S014, true, all, "ac 汲取 B +1/2/3"),
            (S015, false, all, "Xc 流射 +1/2/3"),
            (S015, true, all, "Ac 簇射 +1/2/3"),
            (S016, false, all, "Gc 弹跳 A +1/2/3"),
            (S016, true, all, "Dc 弹跳 B +1/2/3"),
            (S017, false, all, "rC 缠绕 +1/2/3"),
            (S017, true, W098B_COL_MISSILE, "CC 双生弹 仅+2"),
            (S019, false, uo, "uc 蓝链 +1/+3（无 +2）"),
            (S019, true, uo, "Uc 红链 +1/+3（无 +2）"),
            (S012, true, all, "tB 凤凰弹 +1/2/3"),
        ];
        for (id, alt, want, why) in t {
            assert_eq!(w098b_col_mask(*id, *alt), *want, "{why}（{id:?} alt={alt}）");
        }
    }

    /// S009 小子弹撞柱（`Av[+3]`+`xv=-1`，`BB` 只对 `nv==1` 伤害）→ **被销毁、不伤柱**。
    #[test]
    fn s009_minor_collides_pillar_no_damage() {
        let mut world = World::new(2, 0x9002);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(1.0), Fix64::ZERO), 24.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::W098b {
                proj: crate::skill::W098bProjKind::Straight,
                vel: Vec2::new(Fix64::from_num(600.0), Fix64::ZERO),
                speed: Fix64::from_num(600.0),
                radius: Fix64::from_num(21.0),
                remaining: Fix64::from_num(1.2),
                life: Fix64::from_num(1.2),
                gx: Fix64::from_num(3.0),
                pillar_dmg: Fix64::ZERO,
                kb_ji: Fix64::from_num(0.65),
                ignite: None,
                blast: None,
                target: None,
                bob_phase: BoomerangPhase::Out,
                on_hit: crate::skill::W098bOnHit::Ki,
                debuff_dur: Fix64::ZERO,
                lateral: Fix64::ZERO,
                forward_dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                out_dist: Fix64::from_num(720.0),
                burst: 0,
                emit_cooldown: Fix64::ZERO,
                emit_angle: 0.0,
                pillar_bounce: false,
                pillar_rest: Fix64::ZERO,
                lightning_dmg: Fix64::ZERO,
                weaken_armed: false,
                blast_dmg: Fix64::ZERO,
                blast_floor: Fix64::ZERO,
                blast_on_expiry: false,
                is_fireball: false,
                class: ProjClass::NoReflect,
                direct_dmg: None,
                chase: None,
                col_mask: W098B_COL_UNIT | W098B_COL_OBSTACLE,
                s009_role: S009_ROLE_NONE,
            },
            pos: Vec2::new(d60(1.0), Fix64::ZERO), // 与柱重叠
            alive: true,
        });
        let hp0 = world.obstacles[0].hp;
        world.step(vec![PlayerInput::default(); 2], dt);
        assert_eq!(world.obstacles[0].hp, hp0, "小子弹撞柱不应伤柱（BB 只对 nv==1 伤害）");
        assert!(
            !world.projectiles.iter().any(|p| matches!(&p.kind, ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Straight, radius, .. } if *radius == Fix64::from_num(21.0))),
            "小子弹撞柱应被销毁"
        );
    }

    /// S009 B 父弹（纯发射器）：每 0.18s 喷 2 枚反向侧弹，侧弹 速度 750 / Rv20 / 寿命 1。
    #[test]
    fn s009b_parent_emits_minors_750_20_1() {
        let mut world = World::new(1, 0x9003);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].forms[SkillId::S009.as_u32() as usize] = true; // B=区域
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(
            vec![PlayerInput { cast: Some((SkillId::S009, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() }],
            dt,
        );
        let none = vec![PlayerInput::default()];
        let mut minor: Option<(f64, f64, f64)> = None;
        for _ in 0..30 {
            world.step(none.clone(), dt);
            for p in world.projectiles.iter() {
                if let ProjectileKind::W098b { proj: crate::skill::W098bProjKind::Straight, radius, speed, life, s009_role: S009_ROLE_NONE, .. } = &p.kind {
                    if *radius == Fix64::from_num(20.0) {
                        minor = Some((radius.to_num::<f64>(), speed.to_num::<f64>(), life.to_num::<f64>()));
                    }
                }
            }
        }
        let (r, sp, lf) = minor.expect("区域形态应喷出 Rv20 侧弹");
        assert!((sp - 750.0).abs() < 1e-3, "B 侧弹速度应 750，实际 {sp}");
        assert!((r - 20.0).abs() < 1e-3, "B 侧弹半径应 20，实际 {r}");
        assert!((lf - 1.0).abs() < 1e-3, "B 侧弹寿命应 1（不随 ei），实际 {lf}");
    }

    /// S009 父弹**直伤固定 3**（098c `FB` 12220：`mI(nr,Vr,3,1.4)`）——不随等级增长；
    /// 只有碎裂出的碎片用分级伤害（`2.5+.5*L`）。
    #[test]
    fn s009_parent_direct_hit_is_fixed_3() {
        let damage_at = |lvl: u32| -> f64 {
            let mut world = World::new(2, 1201);
            world.obstacles.clear();
            world.sandbox = true;
            let dt = Fix64::from_num(1.0 / 60.0);
            world.players[0].team = 0;
            world.players[0].pos = Vec2::ZERO;
            world.players[0].move_target = None;
            world.players[0].set_skill_level(SkillId::S009, lvl);
            world.players[1].team = 1;
            world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
            world.players[1].move_target = None;
            let hp = world.players[1].hp;
            let aim = world.players[1].pos;
            world.step(
                vec![
                    PlayerInput { cast: Some((SkillId::S009, Some(aim))), ..Default::default() },
                    PlayerInput::default(),
                ],
                dt,
            );
            let none = vec![PlayerInput::default(), PlayerInput::default()];
            for _ in 0..30 {
                world.step(none.clone(), dt);
            }
            (hp - world.players[1].hp).to_num::<f64>()
        };
        let d1 = damage_at(1);
        let d8 = damage_at(8);
        assert!(d1 > 0.0, "S009 父弹应命中并造成伤害");
        assert!((d1 - d8).abs() < 1e-3, "S009 父弹直伤应固定 3（不随等级）：L1={d1} vs L8={d8}");
    }

    fn magma_at(world: &mut World, owner: u32, x: i32) -> Projectile {
        world.players[owner as usize].forms[SkillId::S008.as_u32() as usize] = true;
        execute_effects(world, &[(owner, SkillId::S008, Some(Vec2::ZERO))]);
        let mut boulder = world.projectiles.pop().expect("S008B casts a magma boulder");
        let ProjectileKind::W098b { proj, vel, radius, .. } = &mut boulder.kind else {
            panic!("expected a magma boulder");
        };
        assert_eq!(*proj, crate::skill::W098bProjKind::Magma);
        assert_eq!(*radius, Fix64::from_num(72));
        *vel = Vec2::ZERO;
        boulder.pos = Vec2::new(Fix64::from_num(x), Fix64::ZERO);
        boulder
    }

    #[test]
    fn magma_grows_per_eligible_impact_and_keeps_the_radius_after_snapshot() {
        let mut world = fireball_collision_fixture(&[
            (0, -60, 0), (96, 0, 0), (103, 0, 0), (0, 50, 0), (-112, 0, 0),
        ]);
        let boulder = magma_at(&mut world, 0, 0);
        world.projectiles.insert(0, boulder);
        if let ProjectileKind::W098b { col_mask, .. } = &mut world.projectiles[4].kind {
            *col_mask &= !W098B_COL_MISSILE;
        }
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::Star {
                owner: 1,
                radius: Fix64::from_num(30),
                damage_per_sec: Fix64::ZERO,
                heal_per_sec: Fix64::ZERO,
                remaining: Fix64::ONE,
                heal_team: false,
            },
            pos: Vec2::ZERO,
            alive: true,
        });

        let dt = Fix64::from_num(1.0 / 60.0);
        world.step_projectiles(dt, &[]);
        let ProjectileKind::W098b { radius, blast, remaining, .. } = &mut world.projectiles[0].kind else {
            panic!("expected the surviving boulder");
        };
        let expected = Fix64::from_num(72 * 72 + 2 * 1000).sqrt();
        assert!((*radius - expected).abs() < Fix64::from_num(0.0001), "both hostile hits add area");
        let expected_blast = Fix64::from_num(200) * ((Fix64::from_num(128) + expected) / 200).sqrt();
        let blast = blast.expect("a boulder detonates on expiry");
        assert!((blast - expected_blast).abs() < Fix64::from_num(0.0001));
        *remaining = dt;
        assert_eq!(world.projectiles.iter().map(|p| p.owner).collect::<Vec<_>>(), [0, 0, 3, 4, 1]);

        let mut restored = crate::world_ser::world_from_bytes(&crate::world_ser::world_to_bytes(&world))
            .expect("restore the enlarged boulder");
        world.step_projectiles(dt, &[]);
        restored.step_projectiles(dt, &[]);
        assert_eq!(crate::world_ser::state_hash(&world), crate::world_ser::state_hash(&restored));
        assert!(restored.combat_events.iter().any(|event| matches!(
            event, CombatEvent::Explode { radius, .. } if *radius == blast
        )));
    }

    #[test]
    fn colliding_magma_boulders_detonate_once_and_cannot_absorb_afterwards() {
        let mut world = fireball_collision_fixture(&[(0, 0, 0), (0, 0, 0), (230, 0, 0)]);
        world.players[2].team = 2;
        world.projectiles.drain(..2);
        let first = magma_at(&mut world, 0, 0);
        let second = magma_at(&mut world, 1, 130);
        world.projectiles.splice(..0, [first, second]);

        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);

        assert_eq!(world.projectiles.len(), 1, "the later fireball survives");
        assert_eq!(world.projectiles[0].owner, 2);
        let blast_centers: Vec<_> = world.combat_events.iter().filter_map(|event| match event {
            CombatEvent::Explode { pos, .. } => Some(*pos),
            _ => None,
        }).collect();
        assert_eq!(blast_centers, [first.pos, second.pos]);
    }

    #[test]
    fn magma_impact_resolves_a_twin_pair_once() {
        use crate::skill::SkillTree;

        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut world = fireball_collision_fixture(&[(0, 0, 0); 3]);
        world.projectiles.clear();
        world.players[2].team = 2;
        world.players[2].pos = point(90, 70);
        let boulder = magma_at(&mut world, 0, 0);
        world.projectiles.push(boulder);
        world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
        execute_effects(&mut world, &[(1, SkillId::S017, Some(point(800, 0)))]);
        assert_eq!(world.projectiles.len(), 3);
        for (endpoint, pos) in world.projectiles[1..].iter_mut().zip([point(90, 0), point(90, 140)]) {
            endpoint.pos = pos;
            let ProjectileKind::W098b { vel, .. } = &mut endpoint.kind else {
                panic!("expected a twin endpoint");
            };
            *vel = Vec2::ZERO;
        }
        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
        assert_eq!(world.projectiles.len(), 1);
        assert_eq!(world.lightning_visual.len(), 1);
        assert!(world.players[2].tree_silenced(SkillTree::D));
    }

    fn check_fireball_blast_on_interception(interceptor: SkillId) {
        let mut world = fireball_collision_fixture(&[(0, 0, 0); 3]);
        world.projectiles.clear();
        world.players[0].mastery[1] = 2;
        world.players[2].pos = point(0, 120);
        execute_effects(&mut world, &[(0, SkillId::S000, Some(point(400, 0)))]);
        world.projectiles[0].pos = Vec2::ZERO;
        let ProjectileKind::W098b { vel, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a fireball");
        };
        *vel = Vec2::ZERO;

        if interceptor == SkillId::S008 {
            let boulder = magma_at(&mut world, 1, 90);
            world.projectiles.push(boulder);
        } else {
            world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
            execute_effects(&mut world, &[(1, SkillId::S017, Some(point(800, 0)))]);
            for (endpoint, pos) in world.projectiles[1..].iter_mut().zip([point(45, 0), point(45, 180)]) {
                endpoint.pos = pos;
                let ProjectileKind::W098b { vel, .. } = &mut endpoint.kind else {
                    panic!("expected a twin endpoint");
                };
                *vel = Vec2::ZERO;
            }
        }

        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
        assert_eq!(world.combat_events.iter().filter(|event| matches!(
            event, CombatEvent::Explode { pos, radius } if *pos == Vec2::ZERO && *radius == Fix64::from_num(198.4)
        )).count(), 1, "{interceptor:?}");
        assert!(world.damage_matrix[0][2] > Fix64::ZERO, "{interceptor:?}");
        if interceptor == SkillId::S008 {
            assert_eq!(world.projectiles.len(), 1);
            assert_eq!(world.projectiles[0].owner, 1);
        } else {
            assert!(world.projectiles.is_empty());
            assert_eq!(world.lightning_visual.len(), 1);
        }
    }

    #[test]
    fn fireball_blast_is_preserved_when_intercepted_by_twins() {
        check_fireball_blast_on_interception(SkillId::S017);
    }

    #[test]
    fn fireball_blast_is_preserved_when_intercepted_by_magma() {
        check_fireball_blast_on_interception(SkillId::S008);
    }

    /// S008 岩浆滚石（B 形态）：接触敌人施加「肉饼」减速，寿命尽爆炸。
    #[test]
    fn s008_magma_boulder_pancakes_enemy() {
        let mut world = World::new(2, 998);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S008.as_u32() as usize] = true; // B=岩浆
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[1].team = 1;
        // 第三个敌人站在滚石寿命尽头（098c OB: 400/s x 2s = 800 码）附近，验证寿命尽爆炸
        world.players.push(crate::player::Player::new(2, Vec2::new(d60(13.0), d60(0.5)), Fix64::from_num(30.0)));
        let n = world.players.len();
        world.players[2].team = 1;
        world.players[2].move_target = None;
        world.players[2].radius = Fix64::from_num(30.0);
        let _ = n;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S008, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].has_buff(BuffKind::Pancake), "被滚石压过应「肉饼」减速");
        // 滚石 2s 寿命尽爆炸（覆盖寿命 + 爆炸帧）
        for _ in 0..300 {
            if world.players[2].hp < world.players[2].max_hp {
                break;
            }
            world.step(none.clone(), dt);
        }
        assert!(world.players[2].hp < world.players[2].max_hp, "滚石寿命尽爆炸应伤到尽头处的敌人");
    }

    /// 回归：岩浆滚石**接触**敌人应持续掉血（098c `VB`→buff `rr` DoT），且不涨 Gn。
    #[test]
    fn s008_magma_contact_dot_damages_enemy() {
        let mut world = World::new(2, 5001);
        world.obstacles.clear();
        world.sandbox = true;
        world.configure_regen(0.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S008.as_u32() as usize] = true; // B=岩浆
        world.players[1].pos = Vec2::new(d60(1.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        let growth0 = world.players[0].growth;
        let hp0 = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S008, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..20 {
            world.players[1].pos = Vec2::new(d60(0.5), Fix64::ZERO); // 钉在出生点附近，保证接触
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(world.players[1].hp < hp0, "岩浆接触应造成 DoT 伤害（{hp0} -> {}）", world.players[1].hp);
        assert_eq!(world.players[0].growth, growth0, "岩浆 DoT 不应涨 Gn");
    }

    // ===== B4-T 形态机制 =====

/// S014A 汲取（098c `vc`）：敌人 **移速 −70（可归还）** + 真伤 `5+L` + **回血球**（飞回施法者、抵达后治疗）。
    #[test]
    fn s014a_drain_slow_and_heal() {
        let mut world = World::new(2, 1001);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[0].team = 1;
        world.players[0].hp = Fix64::from_num(40.0);
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        world.players[1].team = 0;
        world.players[1].hp = world.players[1].max_hp; // 便于观察回血球治疗
        let speed_before = world.players[0].base_speed_for_test().to_num::<f64>();
        let hp0 = world.players[0].hp;
        world.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        // 命中应立即把目标移速 −70（098c `Kr=70`；`hR/gR` 是移速）
        assert!(
            world.players[0].has_buff(BuffKind::SpeedSteal(0.0)),
            "目标应被挂上移速转移 buff（098c vc）"
        );
        let speed_mid = world.players[0].base_speed_for_test().to_num::<f64>();
        assert!(
            (speed_before - speed_mid - SPEED_DRAIN).abs() < 1.5,
            "移速应 −70：before={speed_before} mid={speed_mid}"
        );
        // 真伤
        assert!(world.players[0].hp < hp0, "应造成真伤（5+L）");
    }

    /// S014A 回血球（098c `ZB`）：命中敌人后在命中点生成回血球，**飞回施法者**、距 64 内治疗。
    #[test]
    fn s014a_enemy_orb_flies_back_and_heals() {
        let mut world = World::new(2, 1004);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[0].hp = Fix64::from_num(40.0);
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        let hp0 = world.players[0].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].hp > hp0,
            "回血球应飞回施法者并治疗（{hp0} -> {}）",
            world.players[0].hp
        );
    }

    /// S014A 汲取：**到点「拐弯」**（098c `rc` 13173）——飞到点击点后若没命中任何人，
    /// 立刻以 600/s 转向**最近的、非施法者的对象**（`gX!=Er`，**不过滤队伍**），寿命改 `(1+.1ei)×7/6`。
    /// 同时验证射程：`ev = min(点击距离, 700×(1+.1ei))/700`（098c `Xr=(1+.1*ei[ri])*700`）。
    #[test]
    fn s014a_bolt_reaims_to_nearest_object_at_range_end() {
        let mut world = World::new(3, 1201);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 敌人放在**侧向**（不挡路）：到点后它是最近的“对象”（距离 ~190）
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(4.0), d60(3.0)); // (240,180)
        world.players[1].move_target = None;
        // 远处的队友：`rc` 只排除施法者、不过滤队伍 → 不应入选（距离 ~1500）
        world.players[2].team = 0;
        world.players[2].pos = Vec2::new(d60(-20.0), Fix64::ZERO);
        world.players[2].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        let mut first: Option<(Vec2, f64)> = None;
        let mut reaimed: Option<(Vec2, Vec2, f64)> = None; // (位置, 速度, 寿命)
        for _ in 0..200 {
            world.step(none.clone(), dt);
            for pr in world.projectiles.iter() {
                if let ProjectileKind::W098b { vel, remaining, target, on_hit: crate::skill::W098bOnHit::DrainSlow, .. } = &pr.kind {
                    if first.is_none() {
                        first = Some((*vel, remaining.to_num::<f64>()));
                    }
                    if target.is_some() {
                        reaimed = Some((pr.pos, *vel, remaining.to_num::<f64>()));
                    }
                }
            }
            if reaimed.is_some() {
                break;
            }
        }
        let (v0, l0) = first.expect("弹体应生成");
        let (x0, y0) = (v0.x.to_num::<f64>(), v0.y.to_num::<f64>());
        assert!((x0 - 700.0).abs() < 5.0 && y0.abs() < 5.0, "初速应朝点击点 +x 700/s：{v0:?}");
        assert!((l0 - 300.0 / 700.0).abs() < 0.05, "寿命应为 `点击距离/700`（微调后 {l0}，期望 ~0.4286）");
        let (ppos, v1, l1) = reaimed.expect("到点后应重定向（098c `rc`）");
        let want = (Vec2::new(d60(4.0), d60(3.0)) - ppos).normalized() * Fix64::from_num(600.0);
        assert!(
            (v1 - want).length() < Fix64::from_num(1.0),
            "重定向应 600/s 指向最近的敌方对象：got {v1:?} want {want:?}"
        );
        assert!((l1 - 7.0 / 6.0).abs() < 0.02, "重定向后寿命 = (1+.1ei)×7/6：{l1}");
    }

    /// S014A 汲取·减速命中**友军**（098c `vc` · 12962 友军分支）：不是伤害，而是治疗 `5+L` + 友军移速 `+70`；
    /// 且 `vc` 的 `IA(nr)` 在 `if nv[Vr]==1` 块**末尾**（敌/友分支共用）→ **弹体命中友军也销毁**。
    #[test]
    fn s014a_ally_hit_heals_and_consumes_bolt() {
        let mut world = World::new(3, 1203);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0; // 施法者
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 0; // 友军（弹道上 120 处）
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[1].hp = world.players[1].max_hp - Fix64::from_num(20.0);
        world.players[2].team = 1; // 敌人放远，避开
        world.players[2].pos = Vec2::new(d60(-10.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let hp_ally = world.players[1].hp;
        let speed_before = world.players[1].base_speed_for_test().to_num::<f64>();
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        let mut bolt_gone = false;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            let alive = world.projectiles.iter().any(|pr| {
                pr.alive && matches!(&pr.kind, ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::DrainSlow, .. })
            });
            if !alive {
                bolt_gone = true;
                break;
            }
        }
        assert!(bolt_gone, "命中友军后弹体应销毁（098c `vc` 末尾 `IA(nr)`）");
        assert!(world.players[1].hp > hp_ally, "友军应被治疗（098c `PX(Vr,ZO)`，ZO=5+L=6）");
        assert!(
            world.players[1].has_buff(BuffKind::SpeedSteal(0.0)),
            "友军应获移速 +70（098c `gR(Vr,hR(Vr)+Kr)`）"
        );
        let speed_after = world.players[1].base_speed_for_test().to_num::<f64>();
        assert!(
            (speed_after - speed_before - SPEED_DRAIN).abs() < 1.5,
            "友军移速应 +70：before={speed_before} after={speed_after}"
        );
    }

    /// S014B 首段（`ic` 未置位）**不能命中同队**：098c 生成时 `Nv[Nb]=false`（且 `bv` 默认 false）→
    /// 碰撞过滤 `(cn[Vv[gX]]!=cn[Vv[fA]] or (Nv[gX] and Nv[fA]))` 挡住同队。
    /// 本测试把友军**直接放在施法者身上**（距离 0）——若首段能命中，第 0 帧就会吃到 `Gn×1.1`。
    #[test]
    fn s014b_first_leg_cannot_hit_friendly() {
        let mut world = World::new(3, 1204);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S014.as_u32() as usize] = true; // B 形态
        world.players[1].team = 0; // 友军：与施法者重叠
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        world.players[2].team = 1; // 敌人：远
        world.players[2].pos = Vec2::new(d60(20.0), Fix64::ZERO);
        world.players[2].move_target = None;
        let hp_ally = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        let mut saw_first_leg = false;
        for _ in 0..150 {
            world.step(none.clone(), dt);
            for pr in world.projectiles.iter() {
                if let ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::Weaken, weaken_armed, .. } = &pr.kind {
                    if !*weaken_armed {
                        saw_first_leg = true;
                        assert!(
                            !world.players[1].has_buff(BuffKind::GnMult(1.0)),
                            "首段（`Nv=false`）不应命中同队"
                        );
                    }
                }
            }
        }
        assert!(saw_first_leg, "应观察到未置位的首段");
        assert!(
            !world.players[1].has_buff(BuffKind::GnMult(1.0)),
            "友军始终不应被增益（镖已飞远，后来也碰不到）"
        );
        assert_eq!(world.players[1].hp, hp_ally, "友军不应受伤");
    }

    /// S014B `ic` 置位后（= `bv/Nv` 真）能命中**施法者本人**（tooltip：
    /// “If the missile hits friendly units, **including yourself**…”；碰撞条件允许同主相碰）。
    #[test]
    fn s014b_armed_bolt_can_hit_its_own_caster() {
        let mut world = World::new(2, 1205);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S014.as_u32() as usize] = true; // B 形态
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO); // 远处敌人（重定向目标）
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut armed_pos: Option<Vec2> = None;
        for _ in 0..150 {
            world.step(none.clone(), dt);
            if let Some(pr) = world.projectiles.iter().find(|pr| {
                matches!(&pr.kind, ProjectileKind::W098b { on_hit: crate::skill::W098bOnHit::Weaken, weaken_armed: true, .. })
            }) {
                armed_pos = Some(pr.pos);
                break;
            }
        }
        let ppos = armed_pos.expect("应观察到置位后的第二段");
        // 把施法者“送到”镖上（等价于真实里被柱/墙反弹回来的镖撞到自己）
        world.players[0].pos = ppos;
        for _ in 0..4 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].has_buff(BuffKind::GnMult(1.0)),
            "置位后的削弱镖应能命中施法者本人（tooltip: including yourself）"
        );
        assert!(
            !world.players[1].has_buff(BuffKind::GnMult(1.0)),
            "只命中了一人（自己），敌人不应被增益"
        );
    }

    /// S014B 汲取·削弱命中**友军**（098c `oc` 13048 友军分支）：不是伤害——给友军 `Gn ×1.1`，
    /// 且**弹体不销毁**（`IA(nr)` 只在敌方/弹体分支），以 600/s **转向最近的敌方对象**继续飞，寿命改 `(1+.1ei)`。
    #[test]
    fn s014b_ally_hit_buffs_and_reaims_at_enemy() {
        let mut world = World::new(3, 1202);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0; // 施法者
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S014.as_u32() as usize] = true; // B 形态
        world.players[1].team = 0; // 友军（在弹道上，120 处）
        world.players[1].pos = Vec2::new(d60(2.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].team = 1; // 最近的敌人（侧向 240）：重定向目标
        world.players[2].pos = Vec2::new(Fix64::ZERO, d60(4.0));
        world.players[2].move_target = None;
        let hp_ally = world.players[1].hp;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(7.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        let mut alive_after_hit = false;
        let mut reaimed: Option<(Vec2, Vec2, f64)> = None;
        for _ in 0..120 {
            world.step(none.clone(), dt);
            for pr in world.projectiles.iter() {
                if let ProjectileKind::W098b { vel, remaining, target, on_hit: crate::skill::W098bOnHit::Weaken, .. } = &pr.kind {
                    if world.players[1].has_buff(BuffKind::GnMult(1.0)) {
                        alive_after_hit = true;
                    }
                    if target.is_some() {
                        reaimed = Some((pr.pos, *vel, remaining.to_num::<f64>()));
                    }
                }
            }
            if reaimed.is_some() {
                break;
            }
        }
        assert!(
            world.players[1].has_buff(BuffKind::GnMult(1.1)),
            "友军应被增益 `Gn ×1.1`（098c `oc`：`Gn[Vv[Vr]]=Gn[Vv[Vr]]*1.1`）"
        );
        assert_eq!(world.players[1].hp, hp_ally, "命中友军不应造成伤害");
        assert!(alive_after_hit, "命中友军后弹体**不应销毁**（098c `oc` 友军分支无 `IA(nr)`）");
        let (ppos, v1, l1) = reaimed.expect("友军命中后应转向最近的敌方对象");
        let want = (Vec2::new(Fix64::ZERO, d60(4.0)) - ppos).normalized() * Fix64::from_num(600.0);
        assert!(
            (v1 - want).length() < Fix64::from_num(1.0),
            "应 600/s 转向最近的敌方对象：got {v1:?} want {want:?}"
        );
        assert!((l1 - 1.0).abs() < 0.02, "友军分支续命 = (1+.1ei)×1.0：{l1}");
    }

/// S014B 汲取·削弱（098c `oc`）：敌人 `Gn ×0.5`（时长到期自动归还，等价 `yB` 的 `Gn/=ve`）。
    #[test]
    fn s014b_weaken_halves_output() {
        let mut world = World::new(2, 1002);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 1;
        world.players[0].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[1].team = 0;
        world.players[1].forms[SkillId::S014.as_u32() as usize] = true; // B=削弱
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        let growth_before = world.players[0].growth;
        world.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::S014, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].has_buff(BuffKind::GnMult(0.5)),
            "目标应被挂上 `Gn ×0.5`（098c oc）"
        );
        let gn = world.players[0].gn_factor();
        assert!(
            (gn - growth_before * 0.5).abs() < 1e-9,
            "被削弱者输出应 ×0.5：growth={growth_before} gn={gn}"
        );
    }

    /// S016B 弹跳弹·充能：命中刷新该技能冷却。
    #[test]
    fn s016b_recharge_refreshes_cooldown() {
        let mut world = World::new(2, 1003);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].forms[SkillId::S016.as_u32() as usize] = true;
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        // 刻意制造冷却：先施放一次进入 CD
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        let cd_after_cast = world.players[0].caster.cooldown_remaining(SkillId::S016).to_num::<f64>();
        assert!(cd_after_cast > 0.0, "施放后应有冷却");
        // 击中敌人 → 生成魂 → 魂回飞 → 距 64 内才清 CD（098c `dc`/`cc`），不是命中瞬间清。
        world.players[0].caster = crate::skill::Caster::new();
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(8.0), Fix64::ZERO); // 较远：命中与魂到达之间有明显间隔
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S016, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        // 45 帧（≈0.75s）：弹已命中（8×60/900≈0.53s），但魂还在回飞 → CD 仍未清。
        for _ in 0..45 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].hp < world.players[1].max_hp, "充能弹应命中敌人");
        let cd_mid = world.players[0].caster.cooldown_remaining(SkillId::S016).to_num::<f64>();
        assert!(cd_mid > 15.0, "命中瞬间不应立即清 CD（魂还在回飞），实际 {cd_mid}");
        // 再跑到魂飞回施法者（距 400/s，回程≈1.2s）→ CD 清。
        for _ in 0..150 {
            world.step(none.clone(), dt);
        }
        // 魂抵达施法者（400/s，自命中点≈480 → 约 1.04s）→ `Nc` 清冷却。
        // （旧断言 `cd < 19.5` 为**假阳性**——即便魂不动也能过；改判“冷却被清”。）
        let cd = world.players[0].caster.cooldown_remaining(SkillId::S016).to_num::<f64>();
        assert!(cd < 1.0, "魂抵达后应清 S016 冷却（≈0），实际 {cd}");
    }

    // ===== B4-Y 形态机制 =====

    #[test]
    fn lightning_stops_at_enemy_twins_without_disabling_their_silence() {
        use crate::skill::SkillTree;

        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut world = World::new(4, 1308);
        world.obstacles.clear();
        world.ice.clear();
        world.sandbox = true;
        for (player, (x, y, team)) in world.players.iter_mut().zip([
            (-500, 300, 0), (0, -80, 1), (450, -80, 2), (200, 0, 2),
        ]) {
            player.pos = point(x, y);
            player.team = team;
        }
        world.players[0].forms[SkillId::S017.as_u32() as usize] = true;
        execute_effects(&mut world, &[(0, SkillId::S017, Some(point(900, 0)))]);
        let dt = Fix64::from_num(1.0 / 60.0);
        assert_eq!(world.projectiles.len(), 2);
        for (projectile, y) in world.projectiles.iter_mut().zip([-80, 80]) {
            projectile.pos = point(200, y);
            let ProjectileKind::W098b { vel, remaining, radius, .. } = &mut projectile.kind else {
                panic!("expected a twin endpoint");
            };
            *vel = Vec2::ZERO;
            *remaining = dt;
            assert_eq!(*radius, Fix64::from_num(23));
        }

        let aim = Some(point(550, -80));
        let hp_behind = world.players[2].hp;
        let mut friendly = world.clone();
        friendly.players[1].team = 0;
        execute_effects(&mut friendly, &[(1, SkillId::S002, aim)]);
        assert!(friendly.players[2].hp < hp_behind, "a friendly twin does not stop the bolt");

        execute_effects(&mut world, &[(1, SkillId::S002, aim)]);
        assert_eq!(world.lightning_visual.len(), 1);
        let ray_end = world.lightning_visual[0].1;
        assert!((ray_end.x - Fix64::from_num(177)).abs() < Fix64::from_num(0.01));
        assert_eq!(world.players[2].hp, hp_behind);
        assert!(world.projectiles.iter().all(|p| p.alive), "lightning leaves both twins aloft");
        assert!(!world.players[3].tree_silenced(SkillTree::D));

        world.step_projectiles(dt, &[]);
        assert!(world.projectiles.is_empty());
        assert_eq!(world.lightning_visual.len(), 2);
        assert!(world.players[3].tree_silenced(SkillTree::D), "the pair still connects on expiry");
    }

    /// S017B 双生弹（098c `CC`/`cC`/`BC`）：两枚孪生弹到期后，在双弹间连一条线段，
    /// 对到线段**垂距 <100 且落在线段内**的异队施加沉默（我方 
    /// `W098bOnHit::TwinSilence` 的固定配对）。
    #[test]
    fn s017b_twins_silence_along_line_at_expiry() {
        let mut world = World::new(2, 1308);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S017.as_u32() as usize] = true; // B=沉默
        // 敌人在瞄准线上 ~900 处：双弹终点约 (900, ±343)，连线为 x≈900 的竖线 → 命中
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(Fix64::from_num(900.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(Fix64::from_num(900.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        let mut silenced = false;
        for _ in 0..150 {
            world.step(none.clone(), dt);
            // 098c `AC`：逐技能槽沉默（`silenced_trees`），不再用全局 `Silenced`。
            if world.players[1].silenced_trees.iter().any(|s| *s > Fix64::ZERO) {
                silenced = true;
            }
        }
        assert!(silenced, "双生弹到期应在两弹间连线并逐槽沉默线段附近的敌人");
    }

    #[test]
    fn s017b_interception_resolves_the_pair_at_missile_range() {
        use crate::skill::SkillTree;

        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut base = World::new(4, 1308);
        base.obstacles.clear();
        base.sandbox = true;
        for (player, (x, y, team)) in base.players.iter_mut().zip([
            (-500, -500, 0), (200, 0, 1), (200, 70, 0), (301, 0, 3),
        ]) {
            player.pos = point(x, y);
            player.team = team;
        }
        base.players[0].forms[SkillId::S017.as_u32() as usize] = true;
        execute_effects(&mut base, &[
            (0, SkillId::S017, Some(point(900, 0))),
            (1, SkillId::S000, Some(point(900, 0))),
        ]);
        assert_eq!(base.projectiles.len(), 3);
        assert!(base.projectiles[0].kind.twin_pair_id().is_some());
        assert_eq!(base.projectiles[0].kind.twin_pair_id(), base.projectiles[1].kind.twin_pair_id());
        for (projectile, (x, y)) in base.projectiles.iter_mut().zip([
            (200, -80), (200, 80), (247, -80),
        ]) {
            projectile.pos = point(x, y);
            let ProjectileKind::W098b { vel, .. } = &mut projectile.kind else { panic!("expected W098b") };
            *vel = Vec2::ZERO;
        }

        let dt = Fix64::from_num(1.0 / 60.0);
        let mut near_miss = base.clone();
        near_miss.projectiles[2].pos.x = Fix64::from_num(249);
        near_miss.step_projectiles(dt, &[]);
        assert_eq!(near_miss.projectiles.len(), 3);
        assert!(near_miss.lightning_visual.is_empty());

        let mut friendly = base.clone();
        friendly.projectiles[2].owner = 2;
        friendly.step_projectiles(dt, &[]);
        assert_eq!(friendly.projectiles.len(), 3);
        assert!(friendly.lightning_visual.is_empty());

        let mut blocked = base.clone();
        let fireball = blocked.projectiles.pop().unwrap();
        let blocker = Projectile { owner: 0, ..fireball };
        blocked.projectiles.splice(..0, [fireball, blocker]);
        blocked.step_projectiles(dt, &[]);
        assert_eq!(blocked.projectiles.len(), 2, "the first clash consumes both fireballs");
        assert!(blocked.projectiles.iter().all(|p| p.kind.is_twin()));
        assert!(blocked.lightning_visual.is_empty());

        base.step_projectiles(dt, &[]);
        assert!(base.projectiles.is_empty(), "the hit removes both twins and the fireball");
        assert_eq!(base.lightning_visual.as_slice(), &[
            (point(200, -80), point(200, 80), Fix64::from_num(0.4)),
        ]);
        assert!(base.players[1].tree_silenced(SkillTree::D));
        assert!(!base.players[2].tree_silenced(SkillTree::D), "ally is inside the line");
        assert!(!base.players[3].tree_silenced(SkillTree::D), "enemy is outside the line");
        base.step_projectiles(dt, &[]);
        assert_eq!(base.lightning_visual.len(), 1, "the removed pair cannot trigger twice");
    }

    #[test]
    fn s017b_snapshot_preserves_interleaved_pairs_from_one_caster() {
        use crate::skill::SkillTree;
        use crate::world_ser::{state_hash, world_from_bytes, world_to_bytes};

        let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
        let mut world = World::new(4, 1308);
        world.obstacles.clear();
        world.sandbox = true;
        for (player, (x, y, team)) in world.players.iter_mut().zip([
            (0, 0, 0), (200, 0, 1), (600, 0, 2), (400, 0, 3),
        ]) {
            player.pos = point(x, y);
            player.team = team;
        }
        world.players[0].forms[SkillId::S017.as_u32() as usize] = true;
        // Two controlled executions of the real effect with both casts alive.
        execute_effects(&mut world, &[
            (0, SkillId::S017, Some(point(900, 0))),
            (0, SkillId::S017, Some(point(850, 0))),
        ]);
        assert_eq!(world.projectiles.len(), 4);
        let pairs: Vec<_> = world.projectiles.iter().map(|p| p.kind.twin_pair_id()).collect();
        assert!(pairs.iter().all(Option::is_some));
        assert_eq!(pairs[0], pairs[1]);
        assert_eq!(pairs[2], pairs[3]);
        assert_ne!(pairs[0], pairs[2]);

        let dt = Fix64::from_num(1.0 / 60.0);
        for (i, (projectile, (x, y))) in world.projectiles.iter_mut().zip([
            (200, -80), (200, 80), (600, -80), (600, 80),
        ]).enumerate() {
            projectile.pos = point(x, y);
            let ProjectileKind::W098b { vel, remaining, .. } = &mut projectile.kind else { panic!("expected W098b") };
            *vel = Vec2::ZERO;
            // Pair 0 must finish even though one endpoint has time left.
            *remaining = if i == 1 { Fix64::ONE } else { dt };
        }
        world.projectiles.swap(1, 2);
        let mut restored = world_from_bytes(&world_to_bytes(&world)).unwrap();
        assert_eq!(restored.projectiles, world.projectiles);
        world.step_projectiles(dt, &[]);
        restored.step_projectiles(dt, &[]);

        assert!(restored.projectiles.is_empty());
        assert_eq!(restored.lightning_visual, world.lightning_visual);
        assert_eq!(restored.lightning_visual.as_slice(), &[
            (point(200, -80), point(200, 80), Fix64::from_num(0.4)),
            (point(600, -80), point(600, 80), Fix64::from_num(0.4)),
        ]);
        assert!(restored.players[1].tree_silenced(SkillTree::D));
        assert!(restored.players[2].tree_silenced(SkillTree::D));
        assert!(!restored.players[3].tree_silenced(SkillTree::D), "the gap between casts stays clear");
        assert_eq!(state_hash(&restored), state_hash(&world));
    }

    /// 098c `AC` 沉默：**逐技能槽** + 时长随**等级差**（`(5+diff)`）、`diff<-2` 免、R 槽 ×0.5。
    #[test]
    fn ac_silence_per_tree_scales_with_level_gap() {
        use crate::skill::SkillTree;
        let mut world = World::new(2, 4242);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S017.as_u32() as usize] = true; // B=沉默
        world.players[0].skill_levels[SkillId::S017.as_u32() as usize] = 5; // 攻方 S017 等级 5
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(Fix64::from_num(900.0), Fix64::ZERO);
        world.players[1].move_target = None;
        // 受害：G 树 S000 满级 8（diff=-3 → **免疫**）；D 树 S002 等级 1（diff=4 → 沉默 9s）。
        world.players[1].skill_levels[SkillId::S000.as_u32() as usize] = 8;
        world.players[1].skill_levels[SkillId::S002.as_u32() as usize] = 1;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(Fix64::from_num(900.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..150 {
            world.step(none.clone(), dt);
        }
        assert!(
            !world.players[1].tree_silenced(SkillTree::G),
            "G 树等级 8、攻方 5 → diff=-3 → 免疫沉默"
        );
        assert!(
            world.players[1].tree_silenced(SkillTree::D),
            "D 树等级 1、攻方 5 → diff=4 → 应被沉默"
        );
        let d = world.players[1].silenced_trees[SkillTree::D.index()].to_num::<f64>();
        assert!(d > 7.0 && d <= 9.0, "D 树沉默应≈9s（(5+4)），实际 {d}");
    }

    /// S017B 沉默：目标禁施法但可移动；S017A 缠绕：目标定身（move_target 被清）。
    #[test]
    fn s017_silence_blocks_cast_tied_blocks_move() {
        let mut world = World::new(2, 1005);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 1;
        world.players[0].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].move_target = None;
        world.players[1].team = 0;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].move_target = None;
        // B 形态沉默
        world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
        world.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].silenced_trees.iter().any(|s| *s > Fix64::ZERO),
            "B 形态应施加逐槽沉默（098c `AC`）"
        );
        // 098c `AC`：被沉默的是受害者**已购技能所在树**——默认 G 树（S000）被沉默，F 树（S001）不在 7 槽内不受影响。
        world.players[0].caster = crate::skill::Caster::new();
        let m0 = world.players[0].move_target;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S000, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..5 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[0].caster.is_busy() == false, "被沉默树（G/S000）施法应被拒");
        let _ = m0;
        // A 形态缠绕：定身（move_target 被清除）
        let mut world2 = World::new(2, 1005);
        world2.obstacles.clear();
        world2.sandbox = true;
        world2.players[0].team = 1;
        world2.players[0].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world2.players[1].team = 0;
        world2.players[1].pos = Vec2::ZERO;
        world2.players[1].move_target = None;
        world2.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world2.step(none.clone(), dt);
        }
        assert!(world2.players[0].has_buff(BuffKind::Tied), "A 形态应缠绕（Tied）");
        // 被缠绕者试图移动 → move_target 立即被清（定身）
        world2.players[0].move_target = Some(Vec2::new(d60(20.0), Fix64::ZERO));
        world2.step(vec![
            PlayerInput { set_target: Some(Vec2::new(d60(20.0), Fix64::ZERO)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(world2.players[0].move_target.is_none(), "被缠绕者移动目标应被定身清除");
    }

    /// S018B 力场：范围内队友被治疗（heal_team）。
    #[test]
    fn s018b_force_field_heals_allies() {
        let mut world = World::new(3, 1006);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S018.as_u32() as usize] = true; // B=力场
        world.players[1].team = 0; // 队友在落点
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(40.0);
        world.players[1].mana = 50.0; // 验证 PX 的 DX 副作用（治疗同扣张力 奶/2）
        world.players[2].team = 1; // 敌人也在落点
        world.players[2].pos = Vec2::new(d60(3.5), Fix64::ZERO);
        world.players[2].move_target = None;
        world.players[2].hp = Fix64::from_num(50.0);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let h1 = world.players[1].hp.to_num::<f64>();
        let h2 = world.players[2].hp.to_num::<f64>();
        assert!(h1 > 40.0, "力场应治疗队友（40→↑），实际 {h1}");
        assert!(h2 < 50.0, "力场应伤害敌人（50→↓），实际 {h2}");
        // 098c `PX` 内含 `DX(qX/2)`：治疗同时扣被治疗者张力 奶/2。
        assert!(world.players[1].mana < 50.0, "力场治疗应附带扣张力（PX→DX），实际 {}", world.players[1].mana);
    }

    /// S018 引力·力场（B 形态）：范围内敌人**受伤但不受减速**。
    ///
    /// 098c `kc` 对异队只 `yO(659, …, .2+.25*Yr, .2)`（纯 DoT）、`oR` 每 0.25s 只结算 `de`；
    /// `kc`/`Lc`/`oR` 全图**无任何减速**。此前我方多出的「45% 减速」无 098c 出处，已移除。
    #[test]
    fn s018b_force_field_damages_not_slows() {
        let mut world = World::new(2, 1009);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S018.as_u32() as usize] = true; // B=力场
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(60.0);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..30 {
            world.step(none.clone(), dt);
        }
        assert!(world.players[1].hp < Fix64::from_num(60.0), "力场应伤害范围内敌人");
        assert!(
            !world.players[1].has_buff(BuffKind::Slow(0.55)),
            "098c 力场无减速 buff（已移除 45% 减速）"
        );
    }

    /// S018B 力场：**按时长累计**与 098c 一致。
    ///
    /// 098c 是「每 0.18s 脉冲」；我方是「每帧 `DPS·dt`」。二者帧率不同，但
    /// `∫DPS dT` 相同 → 同一时长内累计伤害必须相等。L1 DPS = `1+1.25*1 = 2.25`。
    #[test]
    fn s018b_force_field_cumulative_damage_matches_rate() {
        let mut world = World::new(2, 1010);
        world.obstacles.clear();
        world.sandbox = true;
        world.base_regen = 0.0; // 屏蔽基础回血漂移
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S018.as_u32() as usize] = true; // B=力场
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[1].hp = Fix64::from_num(200.0);
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        // 力场飞行弹到点才会生成 Star；等到场建立。
        let mut guard = 0;
        while !world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Star { .. })) && guard < 120 {
            world.step(none.clone(), dt);
            guard += 1;
        }
        assert!(guard < 120, "力场应在有限时间内建立");
        let hp0 = world.players[1].hp.to_num::<f64>();
        for _ in 0..60 {
            world.step(none.clone(), dt); // 1 秒
        }
        let dealt = hp0 - world.players[1].hp.to_num::<f64>();
        let expected = 2.25; // L1: 1 + 1.25*1
        assert!((dealt - expected).abs() < 0.35, "力场 1s 累计伤害 {dealt} != {expected}");
    }

    /// S019B 红链（文档「红链」）：命中敌人 → 把**施法者**拉向敌人
    /// （与 A 蓝链「拉目标向施法者」方向相反，见 `s019_chain_pulls_target_toward_caster`）。
    #[test]
    fn s019b_red_chain_pulls_caster_to_enemy() {
        let mut world = World::new(2, 1007);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S019.as_u32() as usize] = true; // B=红链
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO); // 敌人在 +x
        world.players[1].move_target = None;
        let x_before = world.players[0].pos.x;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        assert!(
            world.players[0].pos.x > x_before,
            "红链应把施法者拉向敌人（+x），{} -> {}",
            x_before,
            world.players[0].pos.x
        );
    }

    // ===== B4-R 形态机制 =====

    /// S013B 搬运：施法者被搬到目标点（不与敌人换位）。
    #[test]
    fn s013b_relocate_carries_caster() {
        let mut world = World::new(2, 1008);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S013.as_u32() as usize] = true; // B=搬运
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S013, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        // 搬运现在是**弹体**（098c `pB`）：飞抵落点后才把施法者传送过去，故需推进若干帧。
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..60 {
            world.step(none.clone(), dt);
        }
        let d = world.players[0].pos.length().to_num::<f64>();
        assert!(d > 300.0, "搬运应把施法者搬到远处（>300），实际 {d}");
        // 对照 A 形态（置换）：点空地时也是自己瞬移，但点敌人时换位——本测试验证 B 后不互换
    }

    /// S013B 搬运（098c `pB` tooltip）：弹体撞到**非术士障碍物**时，施法者与该障碍物互换位置
    /// （否则弹体被柱子挡下，施法者永远到不了）。
    #[test]
    fn s013b_relocate_bolt_hitting_obstacle_carries_caster() {
        let mut world = World::new(2, 1011);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S013.as_u32() as usize] = true; // B=搬运
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(30.0), d60(30.0));
        world.players[1].move_target = None;
        world.obstacles.push(Obstacle::new(Vec2::new(d60(5.0), Fix64::ZERO), 24.0));
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S013, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let none = vec![PlayerInput::default(), PlayerInput::default()];
        for _ in 0..40 {
            world.step(none.clone(), dt);
        }
        let d = world.players[0].pos.length().to_num::<f64>();
        // 弹体在「柱半径 24 + 弹半径 40」处就被判定撞柱 → 施法者落在柱子前沿（≈240）。
        assert!((200.0..=340.0).contains(&d), "撞柱应把施法者搬到柱子处（≈240~300），实际 {d}");
    }

    fn carry_fixture() -> World {
        let mut world = World::new(3, 1009);
        world.obstacles.clear();
        world.ice.clear();
        world.sandbox = true;
        world.players[0].team = 0;
        world.players[0].pos = point(-400, 0);
        world.players[0].move_target = Some(point(-350, 0));
        world.players[0].forms[SkillId::S013.as_u32() as usize] = true;
        world.players[1].team = 1;
        world.players[1].pos = point(600, 400);
        world.players[1].mastery[1] = 2;
        world.players[2].team = 2;
        world.players[2].pos = point(600, -400);
        execute_effects(&mut world, &[(0, SkillId::S013, Some(point(500, 0)))]);
        world.projectiles[0].pos = point(304, 0);
        let ProjectileKind::W098b { vel, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a carrier");
        };
        *vel = Vec2::ZERO;
        world
    }

    fn carry_fireball_fixture() -> World {
        let mut world = carry_fixture();
        execute_effects(&mut world, &[(1, SkillId::S000, Some(point(1500, 400)))]);
        world.projectiles[1].pos = point(360, 0);
        let ProjectileKind::W098b { vel, .. } = &mut world.projectiles[1].kind else {
            panic!("expected a fireball");
        };
        *vel = Vec2::ZERO;
        world
    }

    fn carry_shield_fixture() -> World {
        let mut world = carry_fixture();
        world.players[1].pos = Vec2::ZERO;
        execute_effects(&mut world, &[(1, SkillId::S005, None)]);
        world.projectiles[0].pos = point(-75, 0);
        let ProjectileKind::W098b { vel, target, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a carrier");
        };
        *vel = point(800, 0);
        // Older snapshots don't store the original caster separately.
        *target = None;
        world
    }

    #[test]
    fn s013b_reflects_but_expiry_still_moves_the_original_caster() {
        let mut world = carry_shield_fixture();
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step_projectiles(dt, &[]);
        assert_eq!(world.projectiles[0].owner, 1);
        assert_eq!(world.players[0].pos, point(-400, 0));
        assert_eq!(world.players[1].pos, Vec2::ZERO);
        let ProjectileKind::W098b { vel, target, remaining, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a carrier");
        };
        assert_eq!(*vel, point(-800, 0));
        assert_eq!(*target, Some(0));
        *remaining = Fix64::from_num(0.005);
        let landing = world.projectiles[0].pos - point(4, 0);

        let mut restored = crate::world_ser::world_from_bytes(&crate::world_ser::world_to_bytes(&world))
            .expect("restore a reflected carrier");
        restored.step_projectiles(dt, &[]);
        assert!(restored.projectiles.is_empty());
        assert!((restored.players[0].pos.x - landing.x).abs() < Fix64::from_num(0.0001));
        assert_eq!(restored.players[1].pos, Vec2::ZERO);

        world.obstacles.push(Obstacle::new(point(-155, 0), 36.0));
        world.step_projectiles(dt, &[]);
        assert!(world.projectiles.is_empty());
        assert_eq!(world.players[0].pos, point(-155, 0));
        assert_eq!(world.obstacles[0].pos, point(-400, 0));
    }

    #[test]
    fn s013b_passes_unshielded_bodies_and_misses_outside_the_shield_edge() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut unshielded = carry_shield_fixture();
        unshielded.players[1].remove_buff(BuffKind::Reflect);
        let mut miss = carry_shield_fixture();
        let ProjectileKind::W098b { radius, .. } = miss.projectiles[0].kind else {
            panic!("expected a carrier");
        };
        miss.projectiles[0].pos.y = miss.players[1].radius + radius + Fix64::ONE;
        for world in [&mut unshielded, &mut miss] {
            for _ in 0..10 {
                world.step_projectiles(dt, &[]);
            }
            assert_eq!(world.projectiles.len(), 1);
            assert_eq!(world.projectiles[0].owner, 0);
            assert!(world.projectiles[0].pos.x > world.players[1].radius);
            assert_eq!(world.players[0].pos, point(-400, 0));
        }
    }

    #[test]
    fn s013b_uses_the_first_pillar_or_shield_and_keeps_its_caster_for_missile_swaps() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut world = carry_shield_fixture();
        let mut pillar_first = world.clone();
        pillar_first.projectiles[0].pos = point(-80, 0);
        pillar_first.obstacles.push(Obstacle::new(point(-5, 0), 32.0));
        pillar_first.step_projectiles(dt, &[]);
        assert!(pillar_first.projectiles.is_empty());
        assert_eq!(pillar_first.players[0].pos, point(-5, 0));
        assert_eq!(pillar_first.obstacles[0].pos, point(-400, 0));
        assert_eq!(pillar_first.players[1].pos, Vec2::ZERO);

        world.step_projectiles(dt, &[]);
        assert_eq!(world.projectiles[0].owner, 1);
        execute_effects(&mut world, &[(2, SkillId::S000, Some(point(1500, -400)))]);
        world.projectiles[1].pos = point(-138, 0);
        let ProjectileKind::W098b { vel, .. } = &mut world.projectiles[1].kind else {
            panic!("expected a fireball");
        };
        *vel = Vec2::ZERO;
        world.step_projectiles(dt, &[]);
        assert_eq!(world.players[0].pos, point(-138, 0));
        assert_eq!(world.players[1].pos, Vec2::ZERO);
        assert_eq!(world.projectiles.len(), 1);
        assert_eq!(world.projectiles[0].pos, point(-400, 0));
        assert_eq!(world.projectiles[0].owner, 2);
    }

    #[test]
    fn s013b_carries_one_twin_endpoint_and_the_pair_still_links_at_expiry() {
        let mut world = carry_fixture();
        world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
        world.players[2].pos = point(0, 60);
        execute_effects(&mut world, &[(1, SkillId::S017, Some(point(1500, 400)))]);
        for (endpoint, position) in world.projectiles[1..].iter_mut().zip([point(350, 0), point(450, 0)]) {
            endpoint.pos = position;
            let ProjectileKind::W098b { vel, .. } = &mut endpoint.kind else {
                panic!("expected a twin endpoint");
            };
            *vel = Vec2::ZERO;
        }

        let dt = Fix64::from_num(1.0 / 60.0);
        world.step_projectiles(dt, &[]);
        assert_eq!(world.players[0].pos, point(350, 0));
        assert_eq!(world.projectiles.len(), 2);
        assert_eq!(world.projectiles[0].pos, point(-400, 0));
        assert_eq!(world.projectiles[1].pos, point(450, 0));
        assert!(world.lightning_visual.is_empty());
        assert!(world.projectiles[0].kind.twin_pair_id().is_some());
        assert_eq!(world.projectiles[0].kind.twin_pair_id(), world.projectiles[1].kind.twin_pair_id());
        let ProjectileKind::W098b { remaining, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a twin endpoint");
        };
        *remaining = dt;

        world.step_projectiles(dt, &[]);
        assert!(world.projectiles.is_empty());
        assert_eq!(world.lightning_visual.len(), 1);
        assert!(world.players[2].tree_silenced(crate::skill::SkillTree::D));
    }

    #[test]
    fn s013b_carries_magma_without_growing_it_or_absorbing_at_its_old_position() {
        let mut world = carry_fixture();
        let boulder = magma_at(&mut world, 1, 400);
        world.projectiles.push(boulder);
        execute_effects(&mut world, &[(2, SkillId::S000, Some(point(1500, -400)))]);
        world.projectiles[2].pos = point(490, 0);
        let ProjectileKind::W098b { vel, .. } = &mut world.projectiles[2].kind else {
            panic!("expected a fireball");
        };
        *vel = Vec2::ZERO;

        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);
        assert_eq!(world.players[0].pos, point(400, 0));
        assert_eq!(world.projectiles.len(), 2);
        assert_eq!(world.projectiles[0].pos, point(-400, 0));
        assert_eq!(world.projectiles[0].owner, 1);
        assert_eq!(world.projectiles[0].kind.missile_radius(), Fix64::from_num(72));
        assert_eq!(world.projectiles[1].pos, point(490, 0));
        assert!(!world.combat_events.iter().any(|e| matches!(e, CombatEvent::Explode { .. })));
    }

    #[test]
    fn s013b_swaps_caster_with_enemy_fireball_without_detonating_it() {
        let mut base = carry_fireball_fixture();
        let ProjectileKind::W098b { vel, remaining, .. } = &mut base.projectiles[1].kind else {
            panic!("expected a fireball");
        };
        *vel = point(400, 0);
        let dt = Fix64::from_num(1.0 / 60.0);
        let remaining = *remaining - dt;
        let destination = point(360, 0) + point(400, 0) * dt;

        for reverse in [false, true] {
            let mut world = base.clone();
            if reverse {
                world.projectiles.reverse();
            }
            world.step_projectiles(dt, &[]);
            assert_eq!(world.players[0].pos, destination);
            assert_eq!(world.players[0].move_target, None);
            assert_eq!(world.projectiles.len(), 1);
            let fireball = &world.projectiles[0];
            assert_eq!(fireball.owner, 1);
            assert_eq!(fireball.pos, point(-400, 0));
            assert!(matches!(fireball.kind, ProjectileKind::W098b {
                is_fireball: true, vel, remaining: left, ..
            } if vel == point(400, 0) && left == remaining));
            assert!(!world.combat_events.iter().any(|e| matches!(e, CombatEvent::Explode { .. })));

            let bytes = crate::world_ser::world_to_bytes(&world);
            let mut restored = crate::world_ser::world_from_bytes(&bytes).expect("restore after relocation");
            world.step_projectiles(dt, &[]);
            restored.step_projectiles(dt, &[]);
            assert_eq!(world.projectiles[0].pos, point(-400, 0) + point(400, 0) * dt);
            assert_eq!(crate::world_ser::state_hash(&world), crate::world_ser::state_hash(&restored));
        }
    }

    #[test]
    fn s013b_fireball_swap_invalidates_cached_contact_at_original_position() {
        let mut world = carry_fireball_fixture();
        world.players[2].forms[SkillId::S017.as_u32() as usize] = true;
        execute_effects(&mut world, &[(2, SkillId::S017, Some(point(1500, -400)))]);
        for (endpoint, position) in world.projectiles[2..].iter_mut().zip([point(404, 0), point(404, 180)]) {
            endpoint.pos = position;
            let ProjectileKind::W098b { vel, .. } = &mut endpoint.kind else {
                panic!("expected a twin endpoint");
            };
            *vel = Vec2::ZERO;
        }

        world.step_projectiles(Fix64::from_num(1.0 / 60.0), &[]);

        assert_eq!(world.players[0].pos, point(360, 0));
        assert_eq!(world.projectiles.len(), 3);
        assert_eq!(world.projectiles[0].pos, point(-400, 0));
        assert!(world.lightning_visual.is_empty());
    }

    #[test]
    fn s013b_fireball_swap_preserves_the_shooters_lava_attribution() {
        let dt = Fix64::from_num(1.0 / 60.0);
        for previous_attacker in [None, Some(2)] {
            let mut world = carry_fireball_fixture();
            if let Some(attacker) = previous_attacker {
                world.damage_player(1, Fix64::from_num(7), Some(attacker));
            }
            let prior_damage = world.damage_matrix[2][1];
            world.step_projectiles(dt, &[]);
            assert_eq!(world.players[0].pos, point(360, 0));
            assert_eq!(world.players[1].last_hit_by, previous_attacker);

            world.sandbox = false;
            world.configure_regen(0.0);
            world.players[1].pos = Vec2::new(world.arena_radius + Fix64::from_num(200), Fix64::ZERO);
            world.players[1].hp = Fix64::from_num(0.25);
            world.step(vec![PlayerInput::default(); 3], dt);
            assert!(world.players[1].alive);
            assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
            assert_eq!(world.damage_matrix[2][1] > prior_damage, previous_attacker.is_some());

            world.step(vec![PlayerInput::default(); 3], dt);
            assert!(!world.players[1].alive);
            let expected_kills: Vec<_> = previous_attacker.into_iter().map(|attacker| (attacker, 1)).collect();
            assert_eq!(world.take_kills(), expected_kills);
        }
    }

    /// S012B 凤凰：冲刺中转向 → 转向处发射凤凰弹。
    #[test]
    fn s012b_phoenix_redirect_spawns_missile() {
        let mut world = World::new(2, 1009);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true; // B=凤凰
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(6.0), d60(3.0));
        world.players[1].move_target = None;
        // 朝右冲刺，随后转向敌人方向 → 转向处应发凤凰弹
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        // 098c `UB`：只有**疾风步状态**（`Fr[gX]`）中移动指令才会发射凤凰弹。
        world.players[0].windwalk_state = Fix64::from_num(3.0);
        world.step(vec![
            PlayerInput { set_target: Some(Vec2::new(d60(6.0), d60(3.0))), phoenix_order: true, ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let mut spawned = false;
        for _ in 0..40 {
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
            if world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b { .. })) {
                spawned = true;
            }
        }
        assert!(spawned, "凤凰转向应发射凤凰弹");
        assert!(world.players[1].hp < world.players[1].max_hp, "凤凰弹/接触应伤害敌人");
    }

    #[test]
    fn s012b_phoenix_hits_stack_cast_tension_until_individual_deadlines() {
        use crate::item::ItemId;
        use crate::world_ser::{world_from_bytes, world_to_bytes};

        let mut world = World::new(2, 1010);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].team = 0;
        world.players[1].team = 1;
        world.players[0].set_skill_level(SkillId::S012, 5);
        world.players[0].set_skill_level(SkillId::S010, 3);
        for (p, item) in world.players.iter_mut().zip([ItemId::PocketWatch2, ItemId::PocketWatch1]) {
            p.items.push(item);
            p.recompute_item_fx();
        }
        let target = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
        let launch = |world: &mut World| {
            world.players[0].pos = Vec2::ZERO;
            world.players[0].phoenix_remaining = Fix64::ONE;
            world.players[0].windwalk_state = Fix64::ONE;
            world.players[1].pos = target;
            world.step(vec![
                PlayerInput { set_target: Some(target), phoenix_order: true, ..Default::default() },
                PlayerInput::default(),
            ], Fix64::ZERO);
        };
        let flight = Fix64::from_num(0.1);
        launch(&mut world);
        let packed = world_to_bytes(&world);
        let mut world = world_from_bytes(&packed).expect("restore a flying phoenix missile");
        let mut reflected = world.clone();
        reflected.players[1].add_buff(BuffKind::Reflect, 1.0);
        reflected.step_projectiles(flight, &[]);
        assert!(reflected.players[1].phoenix_marks.is_empty(), "reflection must not mark the shield owner");
        assert_eq!(reflected.players[1].mana, 0.0);

        world.step_projectiles(flight, &[]);
        assert_eq!(world.players[1].mana, 8.0, "impact gives only normal damage tension");
        assert!((world.players[1].kb_vel.x - Fix64::from_num(800)).abs() < Fix64::from_num(0.01),
            "098c Phoenix uses a 1.0 knockback multiplier");
        let first = world.players[1].phoenix_marks[0];
        assert_eq!(first.amount, Fix64::from_num(8));
        assert!((first.expires_at.to_num::<f64>() - 6.0 * 1.25 / 1.15).abs() < 0.0001);

        world.time += Fix64::ONE;
        launch(&mut world);
        world.step_projectiles(flight, &[]);
        let second = world.players[1].phoenix_marks[1];
        assert_eq!(second.expires_at - first.expires_at, Fix64::ONE);
        let packed = world_to_bytes(&world);
        let mut world = world_from_bytes(&packed).expect("restore stacked phoenix marks");
        assert_eq!(world.players[1].phoenix_marks, [first, second]);

        // A cast rejected by silence must not add the bonus.
        let cast = vec![PlayerInput::default(), PlayerInput {
            cast: Some((SkillId::S010, None)), ..Default::default()
        }];
        world.players[1].add_debuff(BuffKind::Silenced, 1.0, 1.0);
        let before = world.players[1].mana;
        world.step(cast.clone(), Fix64::ZERO);
        assert_eq!(world.players[1].mana, before);
        world.players[1].remove_buff(BuffKind::Silenced);

        for (at, expected) in [(world.time, 16.0), (first.expires_at, 8.0), (second.expires_at, 0.0)] {
            let mut trial = world.clone();
            trial.time = at;
            trial.step(cast.clone(), Fix64::ZERO);
            assert!(trial.players[1].charging, "test cast must resolve at {at}");
            assert_eq!(trial.players[1].mana - before, expected);
        }
        let mut scrubbed = world.clone();
        scrubbed.players[1].clear_debuffs();
        assert!(scrubbed.players[1].phoenix_marks.is_empty());
        world.players[1].hp = Fix64::ONE;
        world.damage_player(1, Fix64::from_num(100), Some(0));
        assert!(!world.players[1].alive);
        assert!(world.players[1].phoenix_marks.is_empty());
    }

    /// S012B 凤凰弹数值（098c `tB`/`sB`）：速度 1000、半径 44、寿命 1.4×(1+.1ei)、伤害 4+0.5×(R+E)。
    #[test]
    fn s012b_phoenix_missile_matches_098c_numbers() {
        let mut world = World::new(2, 1010);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S012.as_u32() as usize] = true;
        world.players[0].set_skill_level(SkillId::S012, 5);
        world.players[0].set_skill_level(SkillId::S008, 3);
        world.players[0].mastery[2] = 4;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(d60(200.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S012, Some(Vec2::new(d60(8.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        world.players[0].windwalk_state = Fix64::from_num(3.0);
        world.step(vec![
            PlayerInput { set_target: Some(Vec2::new(d60(200.0), Fix64::ZERO)), phoenix_order: true, ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let shot = world.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::W098b { speed, radius, gx, remaining, .. } => Some((*speed, *radius, *gx, *remaining)),
            _ => None,
        }).expect("phoenix missile should spawn");
        assert_eq!(shot.0, Fix64::from_num(1000.0), "098c tB speed");
        assert_eq!(shot.1, Fix64::from_num(44.0), "098c tB radius");
        assert_eq!(shot.2, Fix64::from_num(8.0), "098c sB: 4+0.5*(R5+E3)");
        let rem = shot.3.to_num::<f64>();
        assert!((rem - 1.96).abs() < 0.02, "098c tB life 1.4*(1+.1*4), got {rem}");
    }

    // ===== 冰面系统（098c Idki/YC，冰面批） =====

    /// 冰面确定性生成：同 seed 同布局；50% 概率无冰面。
    #[test]
    fn ice_generation_deterministic() {
        let a = World::new(2, 77);
        let b = World::new(2, 77);
        assert_eq!(a.ice.is_empty(), b.ice.is_empty());
        assert_eq!(a.ice, b.ice, "同 seed 冰面布局应一致");
    }

    /// 冰面滑行：冰面上刹车距离显著更长（抓地 ×0.25）。
    #[test]
    fn ice_slows_braking() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mk = |ice: bool, seed: u64| {
            let mut w = World::new(1, seed);
            w.obstacles.clear();
            w.sandbox = true;
            if ice {
                // 冰面覆盖全场原点附近
                w.ice = vec![(Vec2::ZERO, Fix64::from_num(3000.0))];
            }
            w.players[0].pos = Vec2::ZERO;
            w.players[0].move_target = Some(Vec2::new(d60(3.0), Fix64::ZERO));
            w
        };
        // 各走 60 帧后下达"停"（无目标），再走 60 帧比较残余位移
        let run = |mut w: World| {
            let none = vec![PlayerInput::default()];
            for _ in 0..60 {
                w.step(none.clone(), dt);
            }
            let p0 = w.players[0].pos;
            w.players[0].move_target = None;
            for _ in 0..60 {
                w.step(none.clone(), dt);
            }
            (w.players[0].pos - p0).length().to_num::<f64>()
        };
        let normal = run(mk(false, 78));
        let icy = run(mk(true, 78));
        assert!(icy > normal * 1.5, "冰面滑行距离应显著大于正常地面（{} vs {}）", icy, normal);
    }

    /// 冰面到达不吸附（D14）：到达目标点后保留动量滑过——位置继续前进一段而非停在目标。
    #[test]
    fn ice_arrival_keeps_momentum() {
        let mut world = World::new(1, 80);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.ice = vec![(Vec2::new(d60(6.0), Fix64::ZERO), Fix64::from_num(3000.0))];
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = Some(Vec2::new(d60(3.0), Fix64::ZERO));
        let none = vec![PlayerInput::default()];
        // 走到目标附近（180 码 @ 满速 210 需约 1s，但冰面加速慢 ×0.25）
        let mut reached = false;
        for _ in 0..300 {
            world.step(none.clone(), dt);
            if world.players[0].move_target.is_none() {
                reached = true;
                break;
            }
        }
        assert!(reached, "应到达目标（move_target 被清除）");
        // 到达后应继续滑行（动量保留）：再走 10 帧，位置应继续前进
        let p_at_arrival = world.players[0].pos;
        for _ in 0..10 {
            world.step(none.clone(), dt);
        }
        let slide = (world.players[0].pos - p_at_arrival).length().to_num::<f64>();
        assert!(slide > 5.0, "冰面到达后应带动量滑过（10 帧滑距 >5），实际 {slide}");
        // 最终应自然停住（摩擦兜底）
        for _ in 0..600 {
            world.step(none.clone(), dt);
        }
        let v_final = world.players[0].cur_vel.length().to_num::<f64>();
        assert!(v_final < 1.0, "冰面摩擦应使角色最终停住，残余速度 {v_final}");
    }

    /// 击退地形阻尼：冰面被击退滑更远（`×0.98^(5/9)≈0.98884` vs 普通 `×0.96^(5/9)≈0.9776`）。
    #[test]
    fn knockback_slides_further_on_ice() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let run = |ice: bool| {
            let mut w = World::new(1, 81);
            w.obstacles.clear();
            w.sandbox = true;
            if ice {
                w.ice = vec![(Vec2::ZERO, Fix64::from_num(5000.0))];
            }
            w.players[0].pos = Vec2::ZERO;
            w.players[0].move_target = None;
            w.players[0].push_knockback(Vec2::new(Fix64::from_num(600.0), Fix64::ZERO));
            let none = vec![PlayerInput::default()];
            for _ in 0..300 {
                w.step(none.clone(), dt);
            }
            w.players[0].pos.x.to_num::<f64>()
        };
        let normal = run(false);
        let icy = run(true);
        assert!(icy > normal * 1.3, "冰面击退滑距应显著更远（{} vs {}）", icy, normal);
    }

    /// 击退并入走位（098c `Q = Y + (Q−Y)`）：被击退期间**仍能按移动命令走位**（可边走边滑）。
    #[test]
    fn knockback_allows_walking() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut w = World::new(1, 707);
        w.obstacles.clear();
        w.sandbox = true;
        w.players[0].pos = Vec2::ZERO;
        w.players[0].move_target = None;
        // 施加 +x 击退，同时持续下达 **+y** 方向的移动命令（与击退垂直）。
        // 若击退“接管走位”（旧行为），则 y 不动；098c 同源则应两者叠加。
        w.players[0].push_knockback(Vec2::new(Fix64::from_num(600.0), Fix64::ZERO));
        let target = Vec2::new(Fix64::ZERO, Fix64::from_num(5000.0));
        for _ in 0..20 {
            w.step(vec![PlayerInput { set_target: Some(target), ..Default::default() }], dt);
        }
        let p = &w.players[0];
        assert!(p.pos.x > Fix64::from_num(50.0), "击退应产生 +x 位移，x={:?}", p.pos.x);
        assert!(
            p.pos.y > Fix64::from_num(50.0),
            "击退期间应能按命令走 +y（098c 同源相加），y={:?}",
            p.pos.y
        );
    }

    /// 冰面不被岩浆侵蚀：冰面上的点即使出圈也不掉血。
    #[test]
    fn ice_immune_to_lava() {
        let mut world = World::new(1, 79);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        // 冰面中心放在远处（出圈处），玩家站上面
        world.ice = vec![(Vec2::new(d60(20.0), Fix64::ZERO), Fix64::from_num(200.0))];
        world.players[0].pos = Vec2::new(d60(20.0), Fix64::ZERO);
        world.players[0].move_target = None;
        let hp = world.players[0].hp;
        let none = vec![PlayerInput::default()];
        for _ in 0..120 {
            world.step(none.clone(), dt);
        }
        assert!(world.on_ice(world.players[0].pos), "玩家应站在冰面上");
        assert_eq!(world.players[0].hp, hp, "冰面应免疫岩浆（不掉血）");
    }

    /// 回归：持续伤害（DoT）**不得**触发 `Gn` 伤害成长。
    ///
    /// 旧 bug：引力场/力场等每帧 `damage_per_sec*dt` 都走 `damage_player` → `Gn×1.1`，
    /// 60Hz 下 `1.1^60 ≈ 300/秒` 指数爆炸，几帧内秒杀满血。
    /// 098c 的 `Gn×1.1` 由 `bv[弹体]` 门控（每发弹体命中一次），DoT 不算。
    #[test]
    fn dot_damage_does_not_grow_gn_or_oneshot() {
        use crate::skill::DefTable;
        // 数值锚：A 形态换算后 DPS ≈ 1.667（L1：每 0.18s 打 0.3）；B 力场 2.25/s（098c 原值）。
        let a = DefTable::def(SkillId::S018).growth.stats(1);
        assert!((a.damage.to_num::<f64>() - 0.3 / 0.18).abs() < 1e-3, "暗物质 L1 DPS 应 ≈ 1.67");
        let b = DefTable::def_alt(SkillId::S018).unwrap().growth.stats(1);
        assert!((b.damage.to_num::<f64>() - 2.25).abs() < 1e-6, "力场 L1 应为 2.25/s");

        // A 形态：坤满 5s（引力场在场），Gn 不变、总伤害有界（不得秒杀）。
        let mut world = World::new(2, 7);
        world.obstacles.clear();
        world.sandbox = true;
        world.configure_regen(0.0); // 关回血，确保测到的是暗物质伤害本身
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        let growth0 = world.players[0].growth;
        world.step(vec![PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(4.0), Fix64::ZERO)))), ..Default::default() }, PlayerInput::default()], dt);
        for _ in 0..300 {
            world.players[1].move_target = None;
            world.players[1].pos = Vec2::new(d60(4.0), Fix64::ZERO); // 钉在伤害半径（274）内
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert_eq!(world.players[0].growth, growth0, "DoT 不应改变攻方 Gn（伤害成长）");
        let lost = 100.0 - world.players[1].hp.to_num::<f64>();
        assert!(lost > 1.0 && lost < 40.0, "暗物质 5s 总伤害应有界且非零（实测 {lost}）");

        // B 形态（力场）：同样不得涨 Gn / 秒杀。
        let mut world = World::new(2, 8);
        world.obstacles.clear();
        world.sandbox = true;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[0].forms[SkillId::S018.as_u32() as usize] = true; // B=力场
        world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        let growth0 = world.players[0].growth;
        world.step(vec![PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() }, PlayerInput::default()], dt);
        for _ in 0..300 {
            world.players[1].move_target = None;
            world.players[1].pos = Vec2::new(d60(3.0), Fix64::ZERO); // 钉在场内，满 5s
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert_eq!(world.players[0].growth, growth0, "力场 DoT 不应改变攻方 Gn");
        let lost = 100.0 - world.players[1].hp.to_num::<f64>();
        assert!(lost < 30.0, "力场 5s 总伤害应有界（实测 {lost}）");
    }

    /// 回归：`YI` 沿线切割仅红链命中**队友/柱子**时开启（098c `sc`/`DA` 4318）；
    /// 蓝链、红链命中敌人都**不**切割。
    #[test]
    fn s019_chain_beam_flags_match_098c() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let find = |w: &World| -> Option<(bool, f64, TetherPull, TetherAnchor, bool)> {
            w.projectiles.iter().find_map(|p| match &p.kind {
                ProjectileKind::Tether { beam, beam_dps, pull, anchor, red, .. } => {
                    Some((*beam, beam_dps.to_num::<f64>(), *pull, *anchor, *red))
                }
                _ => None,
            })
        };
        let run = |red: bool, target_team: u8| -> World {
            let mut w = World::new(2, if red { 6002 } else { 6001 });
            w.obstacles.clear();
            w.sandbox = true;
            w.players[0].pos = Vec2::ZERO;
            w.players[0].team = 0;
            w.players[0].move_target = None;
            w.players[0].forms[SkillId::S019.as_u32() as usize] = red;
            w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            w.players[1].team = target_team;
            w.players[1].move_target = None;
            w.step(vec![
                PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            for _ in 0..40 {
                w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
            }
            w
        };
        // 蓝链 vs 敌人：无 YI，拉目标向施法者，蓝形态。
        let w = run(false, 1);
        let (beam, dps, pull, _, red) = find(&w).expect("蓝链应生成 Tether");
        assert!(!beam && dps == 0.0, "蓝链不切割");
        assert_eq!(pull, TetherPull::TargetToOwner);
        assert!(!red, "蓝链应为蓝形态（视觉）");
        // 红链 vs 敌人：无 YI，拉施法者向敌人，**红形态**（视觉不能只看 beam）。
        let w = run(true, 1);
        let (beam, dps, pull, _, red) = find(&w).expect("红链应生成 Tether");
        assert!(!beam && dps == 0.0, "红链命中敌人不切割");
        assert_eq!(pull, TetherPull::OwnerToAnchor);
        assert!(red, "红链命中敌人应为红形态（视觉）");
        // 红链 vs 队友：YI 切割，无拉拽，红形态。
        let w = run(true, 0);
        let (beam, dps, pull, anchor, red) = find(&w).expect("红链应生成 Tether");
        assert!(beam && dps > 0.0, "红链命中队友应切割");
        assert_eq!(pull, TetherPull::None);
        assert_eq!(anchor, TetherAnchor::Player(1));
        assert!(red, "红链命中队友应为红形态");
    }

    /// 回归：锁链链接**按距离**持续（非固定 0.5s）——近距离常驻，超距（>900）断裂。
    #[test]
    fn s019_link_persists_by_range() {
        let mut w = World::new(2, 7001);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(5.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..40 {
            w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "应生成链接");
        // 再保持 2 秒（远超旧 0.5s），链接应仍在。
        for _ in 0..120 {
            w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(
            w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })),
            "近距离链接应持续（>0.5s，非固定时长）"
        );
        // 两人靠到 ≤89 → 断裂（098c：拉到位就松开）。
        for _ in 0..5 {
            w.players[1].pos = Vec2::new(Fix64::from_num(30.0), Fix64::ZERO);
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(
            !w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })),
            "靠到 ≤89 时链接应断裂"
        );
    }

    /// 098c `uc`/`Uc`：链弹**飞行途中**就已隐藏 S019/显示 S031——
    /// 此时不可再发 S019；按 Y = S031(L1) Release 取消在途链弹（`aR`→`iO`）。
    #[test]
    fn s019_bolt_in_flight_blocks_recast_and_s031_cancels() {
        let mut w = World::new(2, 7301);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(Fix64::ZERO, d60(-20.0)); // 远处，避开弹道
        w.players[1].team = 1;
        w.players[1].move_target = None;

        let is_chain_bolt = |k: &ProjectileKind| {
            matches!(k, ProjectileKind::W098b { on_hit, .. }
                if matches!(on_hit, crate::skill::W098bOnHit::ChainPull | crate::skill::W098bOnHit::RedChain))
        };
        let has_bolt = |w: &World| w.projectiles.iter().any(|p| is_chain_bolt(&p.kind));
        let has_tether = |w: &World| w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. }));

        // 朝远处施放 S019，推进到链弹起飞（飞行中）。
        let far = Vec2::new(d60(20.0), Fix64::ZERO);
        let mut fired = false;
        for i in 0..90 {
            let inp = if i == 0 {
                PlayerInput { cast: Some((SkillId::S019, Some(far))), ..Default::default() }
            } else {
                PlayerInput::default()
            };
            w.step(vec![inp, PlayerInput::default()], dt);
            if has_bolt(&w) {
                fired = true;
                break;
            }
        }
        assert!(fired, "S019 链弹应进入飞行");
        assert!(!has_tether(&w), "尚未吸附，不应有 Tether");

        // 飞行途中再按 S019 → 忽略（不发第二枚）。
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(far))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert_eq!(
            w.projectiles.iter().filter(|p| is_chain_bolt(&p.kind)).count(),
            1,
            "飞行途中不应再发链弹"
        );

        // 飞行途中按 S031（Release）→ 取消在途链弹。
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S031, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(!has_bolt(&w), "S031 Release 应取消在途链弹");
        assert!(!has_tether(&w), "取消后不应产生 Tether");
    }

    /// S019 蓝链命中**柱子** → 锚定柱子并把施法者拉向柱子（098c `DA` 4321）。
    /// 柱链不掉柱 HP、不因 `≤89` 断裂。
    #[test]
    fn s019_blue_chain_hooks_pillar_pulls_caster() {
        let mut w = World::new(2, 7101);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO); // 远处，避免干扰
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.obstacles.push(Obstacle { id: 0, pos: Vec2::new(d60(3.0), Fix64::ZERO), radius: Fix64::from_num(40.0), hp: 40 });
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        let t = w.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { anchor, pull, remaining, .. } => Some((*anchor, *pull, *remaining)),
            _ => None,
        }).expect("蓝链撞柱应建立锚定链");
        assert_eq!(t.0, TetherAnchor::Obstacle(0));
        assert_eq!(t.1, TetherPull::OwnerToAnchor);
        assert!(t.2.is_none(), "柱链无定时断裂");
        assert!(w.players[0].pos.x > Fix64::ZERO, "施法者应被拉向柱子（+x），实际 {:?}", w.players[0].pos.x);
        assert_eq!(w.obstacles[0].hp, 40, "链对柱子不应造成伤害");
    }

    /// 柱链不因 `Rr≤89` 断裂（098c `DA` 4294 `nv[Vr]==3` 恒真）。
    #[test]
    fn s019_blue_chain_pillar_link_survives_within_89() {
        let mut w = World::new(2, 7102);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.obstacles.push(Obstacle { id: 0, pos: Vec2::new(d60(3.0), Fix64::ZERO), radius: Fix64::from_num(40.0), hp: 40 });
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..300 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "柱链不应因距离断裂");
    }

    /// 柱被摧毁 → 柱链断裂（098c `DA` 4288 `not av[Vr]`）。
    #[test]
    fn s019_pillar_anchor_breaks_when_pillar_destroyed() {
        let mut w = World::new(2, 7103);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.obstacles.push(Obstacle { id: 0, pos: Vec2::new(d60(3.0), Fix64::ZERO), radius: Fix64::from_num(40.0), hp: 40 });
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..20 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })));
        w.obstacles.clear(); // 模拟柱被摧毁
        w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        assert!(!w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "柱被摧毁后柱链应断裂");
    }

    /// S019 红链命中柱子 → `YI` 切割链 + 施法者 +100 移速（098c `sc`）。
    #[test]
    fn s019_red_chain_pillar_lightning_and_speed() {
        let mut w = World::new(2, 7104);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[0].forms[SkillId::S019.as_u32() as usize] = true; // 红链
        w.players[1].pos = Vec2::new(d60(40.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.obstacles.push(Obstacle { id: 0, pos: Vec2::new(d60(3.0), Fix64::ZERO), radius: Fix64::from_num(40.0), hp: 40 });
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(10.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..40 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        let t = w.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { anchor, beam, beam_dps, remaining, .. } => Some((*anchor, *beam, *beam_dps, *remaining)),
            _ => None,
        }).expect("红链撞柱应建立链");
        assert_eq!(t.0, TetherAnchor::Obstacle(0));
        assert!(t.1 && t.2 > Fix64::ZERO, "红链撞柱应开 YI 切割");
        assert!(t.3.is_some(), "红链撞柱应有 4.5×jn 定时断链");
        assert!(w.players[0].has_buff(BuffKind::ChainSpeed(0.0)), "施法者应获 +100 移速");
        assert_eq!(w.obstacles[0].hp, 40, "链不应伤害柱子");
    }

    /// S019 蓝链也能命中**队友**（098c 碰撞 `Nv`）并拉之。
    #[test]
    fn s019_blue_chain_hits_ally() {
        let mut w = World::new(2, 7105);
        w.obstacles.clear();
        w.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        w.players[1].team = 0; // 同队
        w.players[1].move_target = None;
        let x_before = w.players[1].pos.x;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..90 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        let t = w.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { anchor, pull, .. } => Some((*anchor, *pull)),
            _ => None,
        }).expect("蓝链应命中队友并建立链");
        assert_eq!(t.0, TetherAnchor::Player(1));
        assert_eq!(t.1, TetherPull::TargetToOwner);
        assert!(w.players[1].pos.x < x_before, "队友应被拉向施法者");
    }

    /// `YI` 沿线切割只伤**异队**（098c `if cn[Vv[gX]]!=cn[jI]`）——队友站在连线上不应受伤。
    #[test]
    fn s019_beam_only_cuts_enemies() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut w = World::new(4, 7301);
        w.obstacles.clear();
        w.sandbox = true;
        w.configure_regen(0.0);
        // p0 施法者(队0)、p1 锚点队友(队0)、p2 队友(队0) 在连线上、p3 敌人(队1) 在连线上。
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(10.0), Fix64::ZERO);
        w.players[1].team = 0;
        w.players[1].move_target = None;
        w.players[2].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        w.players[2].team = 0;
        w.players[2].move_target = None;
        w.players[3].pos = Vec2::new(d60(7.0), Fix64::ZERO);
        w.players[3].team = 1;
        w.players[3].move_target = None;
        let hp_atky = w.players[2].hp;
        let hp_enemy = w.players[3].hp;
        w.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Tether {
                owner: 0,
                anchor: TetherAnchor::Player(1),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::from_num(10.0),
                pull: TetherPull::None,
                remaining: Some(Fix64::from_num(5.0)),
                beam: true,
                red: true,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        for _ in 0..30 {
            // 钉住位置，避免碰撞推挤把目标挤出线段。
            w.players[1].pos = Vec2::new(d60(10.0), Fix64::ZERO);
            w.players[2].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            w.players[3].pos = Vec2::new(d60(7.0), Fix64::ZERO);
            w.step(vec![
                PlayerInput::default(),
                PlayerInput::default(),
                PlayerInput::default(),
                PlayerInput::default(),
            ], dt);
        }
        assert!(w.players[3].hp < hp_enemy, "敌人在连线上应被 YI 切割");
        assert_eq!(w.players[2].hp, hp_atky, "队友在连线上不应被 YI 切割");
    }

    /// 098c `YI` 的切割半宽是固定 `Lr=75`（不是目标半径）：
    /// 离连线 60 的敌人受伤；离连线 90 的不受伤。
    #[test]
    fn s019_beam_half_width_is_75() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut w = World::new(4, 7403);
        w.obstacles.clear();
        w.sandbox = true;
        w.configure_regen(0.0);
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(10.0), Fix64::ZERO); // 队友锚点
        w.players[1].team = 0;
        w.players[1].move_target = None;
        w.players[2].pos = Vec2::new(d60(5.0), Fix64::from_num(60.0)); // 离连线 60 < 75
        w.players[2].team = 1;
        w.players[2].move_target = None;
        w.players[3].pos = Vec2::new(d60(5.0), Fix64::from_num(90.0)); // 离连线 90 > 75
        w.players[3].team = 1;
        w.players[3].move_target = None;
        let hp_in = w.players[2].hp;
        let hp_out = w.players[3].hp;
        w.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Tether {
                owner: 0,
                anchor: TetherAnchor::Player(1),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::from_num(10.0),
                pull: TetherPull::None,
                remaining: Some(Fix64::from_num(5.0)),
                beam: true,
                red: true,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        for _ in 0..30 {
            w.players[1].pos = Vec2::new(d60(10.0), Fix64::ZERO);
            w.players[2].pos = Vec2::new(d60(5.0), Fix64::from_num(60.0));
            w.players[3].pos = Vec2::new(d60(5.0), Fix64::from_num(90.0));
            w.step(vec![
                PlayerInput::default(),
                PlayerInput::default(),
                PlayerInput::default(),
                PlayerInput::default(),
            ], dt);
        }
        assert!(w.players[2].hp < hp_in, "离连线 60（<75）的敌人应被切割");
        assert_eq!(w.players[3].hp, hp_out, "离连线 90（>75）的敌人不应被切割");
    }

    /// 098c `gC`(S005)/`KR`(S007)：激活时 `VR(self,false)` —— 挣脱**敌方**钩在自己身上的链，
    /// 但保留同队挂上来的链。
    #[test]
    fn s005_s007_escape_enemy_chains_only() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mk = || {
            let mut w = World::new(3, 7401);
            w.obstacles.clear();
            w.sandbox = true;
            w.players[0].pos = Vec2::ZERO;
            w.players[0].team = 0;
            w.players[0].move_target = None;
            w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
            w.players[1].team = 1;
            w.players[1].move_target = None;
            w.players[2].pos = Vec2::new(d60(-5.0), Fix64::ZERO);
            w.players[2].team = 0;
            w.players[2].move_target = None;
            let tether = |owner: u32| Projectile {
                owner,
                kind: ProjectileKind::Tether {
                    owner,
                    anchor: TetherAnchor::Player(0),
                    damage_per_sec: Fix64::ZERO,
                    beam_dps: Fix64::ZERO,
                    pull: TetherPull::TargetToOwner,
                    remaining: Some(Fix64::from_num(60.0)),
                    beam: false,
                    red: false,
                },
                pos: Vec2::ZERO,
                alive: true,
            };
            w.projectiles.push(tether(1)); // 敌链钩在 p0
            w.projectiles.push(tether(2)); // 友链钩在 p0
            w
        };
        for skill in [SkillId::S005, SkillId::S007] {
            let mut w = mk();
            w.step(vec![
                PlayerInput { cast: Some((skill, None)), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ], dt);
            for _ in 0..40 {
                w.step(vec![PlayerInput::default(), PlayerInput::default(), PlayerInput::default()], dt);
            }
            let enemy = w.projectiles.iter().any(|p| matches!(&p.kind, ProjectileKind::Tether { owner, .. } if *owner == 1));
            let ally = w.projectiles.iter().any(|p| matches!(&p.kind, ProjectileKind::Tether { owner, .. } if *owner == 2));
            assert!(!enemy, "{skill:?} 应挣脱敌方链");
            assert!(ally, "{skill:?} 不应断同队链");
        }
    }

    /// 098c `AC`（S017B 沉默）：被沉默者 `aR(自己)` —— 断其**自己拥有**的链。
    #[test]
    fn silence_breaks_targets_own_chain() {
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut w = World::new(2, 7402);
        w.obstacles.clear();
        w.sandbox = true;
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.players[1].forms[SkillId::S017.as_u32() as usize] = true; // B=沉默
        // p0 自有一条链。
        w.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Tether {
                owner: 0,
                anchor: TetherAnchor::Player(1),
                damage_per_sec: Fix64::ZERO,
                beam_dps: Fix64::ZERO,
                pull: TetherPull::TargetToOwner,
                remaining: Some(Fix64::from_num(60.0)),
                beam: false,
                red: false,
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        w.step(vec![
            PlayerInput::default(),
            PlayerInput { cast: Some((SkillId::S017, Some(Vec2::ZERO))), ..Default::default() },
        ], dt);
        for _ in 0..80 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(
            w.players[0].silenced_trees.iter().any(|s| *s > Fix64::ZERO),
            "p0 应被逐槽沉默"
        );
        assert!(
            !w.projectiles.iter().any(|p| matches!(&p.kind, ProjectileKind::Tether { owner, .. } if *owner == 0)),
            "沉默应断被沉默者自己的链"
        );
    }

    /// S031：L1 Release 断链；L2 Induce（红链队友/柱）延长 `3×jn` + 自伤 4。
    #[test]
    fn s031_release_and_induce() {
        let dt = Fix64::from_num(1.0 / 60.0);
        // Release：蓝链命中敌人后按 S031 → 断链。
        let mut w = World::new(2, 7201);
        w.obstacles.clear();
        w.sandbox = true;
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        w.players[1].team = 1;
        w.players[1].move_target = None;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "应先有链");
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S031, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(!w.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Tether { .. })), "Release 应断链");

        // Induce：红链命中队友 → 链有定时；按 S031 → remaining 增大 + 自伤 4。
        let mut w = World::new(2, 7202);
        w.obstacles.clear();
        w.sandbox = true;
        w.players[0].pos = Vec2::ZERO;
        w.players[0].team = 0;
        w.players[0].move_target = None;
        w.players[0].forms[SkillId::S019.as_u32() as usize] = true;
        w.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        w.players[1].team = 0; // 队友
        w.players[1].move_target = None;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S019, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        for _ in 0..60 {
            w.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        let rem0 = w.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { remaining, .. } => *remaining,
            _ => None,
        }).expect("红链应建立链");
        let hp0 = w.players[0].hp;
        w.step(vec![
            PlayerInput { cast: Some((SkillId::S031, None)), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let rem1 = w.projectiles.iter().find_map(|p| match &p.kind {
            ProjectileKind::Tether { remaining, .. } => *remaining,
            _ => None,
        }).expect("Induce 不应断链");
        assert!(rem1 > rem0, "Induce 应延长断链定时器：{rem0:?} -> {rem1:?}");
        assert!(w.players[0].hp < hp0, "Induce 应自伤 4");
    }

    /// 回归：单机试验场场景下，暗物质确实生成飞行弹体，并对敌人造成伤害与位移。
    #[test]
    fn s018_sandbox_spawns_moves_and_hits() {
        let mut world = World::new(2, 4242);
        world.obstacles.clear();
        world.sandbox = true;
        world.configure_regen(0.0);
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(5.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        let hp0 = world.players[1].hp;
        let pos0 = world.players[1].pos;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let mut max_x = 0.0f64;
        for _ in 0..150 {
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
            if let Some(p) = world.projectiles.iter().find(|p| matches!(p.kind, ProjectileKind::Gravity { .. })) {
                max_x = max_x.max(p.pos.x.to_num::<f64>());
            }
        }
        assert!(max_x > 400.0, "暗物质弹体应从施法者飞出一段距离（实测 max_x={max_x}）");
        assert!(world.players[1].hp < hp0, "暗物质应对敌人造成伤害");
        assert!((world.players[1].pos - pos0).length() > Fix64::from_num(2.0), "暗物质应把敌人拉向场心");
    }

    /// 回归：暗物质是**场**，不应被柱子/障碍销毁（旧 bug：它被当实体弹、半径 600 与柱重叠 → 首帧销毁）。
    #[test]
    fn s018_survives_obstacles() {
        let mut world = World::new(2, 999);
        // 在场上放一个柱子，刚好覆盖暗物质出生点（半径 600 会与柱重叠）。
        world.obstacles = vec![Obstacle::new(Vec2::ZERO, 100.0)];
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::new(d60(3.0), Fix64::ZERO);
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert!(
            world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Gravity { .. })),
            "暗物质不应被柱子首帧销毁"
        );
        for _ in 0..30 {
            world.step(vec![PlayerInput::default(), PlayerInput::default()], dt);
        }
        assert!(
            world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Gravity { .. })),
            "暗物质应能存活若干帧（不被障碍销毁）"
        );
    }

    /// S018A 暗物质柱碰撞（098c `Jc`：`Av[+3]=true` + `xv=1`）：撞柱应**镜面反射且不销毁**。
    #[test]
    fn s018a_dark_matter_bounces_off_pillar() {
        let mut world = World::new(2, 0x8018);
        world.obstacles.clear();
        world.obstacles.push(Obstacle::new(Vec2::new(d60(3.0), Fix64::ZERO), 24.0));
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(-8.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[0].caster = crate::skill::Caster::new();
        world.step(
            vec![
                PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(3.0), Fix64::ZERO)))), ..Default::default() },
                PlayerInput::default(),
            ],
            dt,
        );
        let none = vec![PlayerInput::default(); 2];
        let mut reflected = false;
        for _ in 0..60 {
            world.step(none.clone(), dt);
            for pr in world.projectiles.iter() {
                if let ProjectileKind::Gravity { dir, .. } = pr.kind {
                    if dir.x < Fix64::ZERO {
                        reflected = true;
                    }
                }
            }
        }
        assert!(reflected, "暗物质应撞柱反射（dir.x 反向）");
        assert!(
            world.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::Gravity { .. })),
            "反射后暗物质不应销毁"
        );
    }

    /// 回归：暗物质吸力按 098c `Hc/0.03 = Force×5/3`（L1 Force=12 → 20/s）。
    #[test]
    fn s018_pull_speed_is_force_times_five_thirds() {
        let mut world = World::new(2, 77);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(6.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let p = world.projectiles.iter().find(|p| matches!(p.kind, ProjectileKind::Gravity { .. })).unwrap();
        match p.kind {
            ProjectileKind::Gravity { pull_speed, .. } => {
                let v = pull_speed.to_num::<f64>();
                assert!((v - 20.0).abs() < 1e-2, "L1 吸力应 = Force×5/3 = 20/s，实际 {v}");
            }
            _ => unreachable!(),
        }
    }

    /// 回归：引力吸力随距离衰减（098c `Hc×(1−d²/R²)`）——同帧内**近处位移大于远处**。
    #[test]
    fn s018_pull_falls_off_with_distance() {
        let mut world = World::new(3, 321);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].team = 0;
        world.players[0].pos = Vec2::ZERO;
        world.players[0].move_target = None;
        world.players[1].team = 1;
        world.players[1].pos = Vec2::new(Fix64::from_num(100.0), Fix64::ZERO);
        world.players[1].move_target = None;
        world.players[2].team = 1;
        world.players[2].pos = Vec2::new(Fix64::from_num(500.0), Fix64::ZERO);
        world.players[2].move_target = None;
        // 在场心放一个静止的引力场（不推进 movement，直接调 step_area_forces 看一次吸力）。
        world.projectiles.push(Projectile {
            owner: 0,
            kind: ProjectileKind::Gravity {
                dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                speed: Fix64::ZERO,
                radius: Fix64::from_num(600.0),
                pull_speed: Fix64::from_num(12.0),
                damage_per_sec: Fix64::ZERO,
                remaining: Fix64::from_num(5.0),
            },
            pos: Vec2::ZERO,
            alive: true,
        });
        world.step_area_forces(dt);
        let near = world.players[1].pull.length().to_num::<f64>();
        let far = world.players[2].pull.length().to_num::<f64>();
        assert!(near > far, "近处吸力应大于远处：near={near} far={far}");
        assert!(far > 0.0, "600 四舍五入内仍应有吸力，far={far}");
    }

    /// 098c `hc` nv==2：暗物质会把附近的**飞弹**也拉向场心。
    #[test]
    fn s018_pulls_nearby_missiles() {
        let mut world = World::new(2, 55);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].team = 0;
        world.players[0].move_target = None;
        world.players[1].pos = Vec2::new(d60(20.0), Fix64::ZERO);
        world.players[1].team = 1;
        world.players[1].move_target = None;
        // 场心附近放一个朝 +x 飞的飞弹（位于 y=60，应被拉向场心 y=0）。
        world.projectiles.push(Projectile {
            owner: 1,
            kind: ProjectileKind::Bullet {
                dir: Vec2::new(Fix64::ONE, Fix64::ZERO),
                speed: Fix64::from_num(300.0),
                damage: Fix64::from_num(1.0),
                radius: Fix64::from_num(2.0),
                remaining: Fix64::from_num(600.0),
            },
            pos: Vec2::new(d60(2.0), d60(3.0)),
            alive: true,
        });
        // 施放暗物质朝向 (6,0)（场心会从施法者沿 +x 飞）。
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S018, Some(Vec2::new(d60(6.0), Fix64::ZERO)))), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        let y0 = d60(3.0).to_num::<f64>();
        for _ in 0..30 {
            world.step_gravity_pull_projectiles(dt);
        }
        let b = world.projectiles.iter().find(|p| !matches!(p.kind, ProjectileKind::Gravity { .. })).unwrap();
        assert!(b.pos.y.to_num::<f64>() < y0, "missile should be pulled toward hole; y={} y0={}", b.pos.y.to_num::<f64>(), y0);
    }
}
