//! 玩家圆球 —— 确定性移动 / 受力 / buff 统一模型。
//!
//! 原版 `MoveScript` 采用「自走速度 + VelotoAdd 附加速度」的模型：玩家朝目标点以
//! `movespeed` 直走，同时场景里的力场（引力场 / 回拉线等）会往 `VelotoAdd` 里逐帧累加
//! 一个向量，二者相加即为本帧速度。受击（`RBScript::GetPushed`）时玩家失去自走控制，
//! 以给定矢量被推一段时间。
//!
//! 本模块把这三块统一为确定性的结构，供所有把受技能复用的地基：
//! - [`Control`]：强制速度（击退 / 冲锋 / 冲刺斩），带剩余时长。
//! - `pull`：本帧累计的附加速度（引力场 / 回拉线等持续力）。
//! - [`Buff`]：统一的自buff/减益（加速、护盾、隐身、束缚……），可加减、计时、到期回收。

use crate::balance::Balance;
use crate::fix::{Fix64, Vec2};
use crate::skill::{Caster, SkillId};

/// shift 指令类型（War3 式预排指令，入队后依次执行）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Cmd {
    /// 移动到目标点。
    Move(Vec2),
    /// 施放技能（含点目标）。
    Cast(SkillId, Option<Vec2>),
    /// 停手/停止移动（清移动目标）。
    Stop,
}

/// 命令队列长度上限。
pub const MAX_CMDS: usize = 8;

/// 玩家常量（与原版数值相符的量级）。数值权威源见 [`crate::balance::Balance`]。
pub const BASE_SPEED: f64 = Balance::default().base_speed;
pub const DEFAULT_RADIUS: f64 = Balance::default().default_radius;
pub const MAX_HP: f64 = Balance::default().max_hp;

/// 098b 击退衰减（D8）：`jr=Hr×(1-.96)` 出处——击退速度每 0.03s ×0.96；
/// 换算到 1/60 步长：0.96^((1/60)/0.03) = 0.96^(5/9) ≈ 0.97759。
pub const W098B_KB_DECAY_PER_FRAME: f64 = 0.977_59; // = 0.96^(5/9)（const 不能调 powf，预计算）
/// 冰面阻尼（098c `ua==3` 支 `×0.98/帧@0.03s`）：换算到 1/60 = `0.98^(5/9) ≈ 0.988_84`。
/// 走位滑行与击退衰减**同用**它（098c 冰面两者都在同一 `Q←(Q+…)×0.98` 里）。
pub const ICE_DECAY_PER_FRAME: f64 = 0.988_84; // = 0.98^(5/9)
/// 衰减模型名义时长上限（秒）：初速 2000 衰减到阈值约需 2.6s，留余量防数值残留。
pub const W098B_KB_MAX_TIME: f64 = 3.5;
/// 自走起步的加速度（速度/秒²）。决定起步多快到达满速。
pub const ACCEL: f64 = Balance::default().accel;
/// 自走刹停的减速度（速度/秒²）。决定松手/到达后多快停下。
pub const DECEL: f64 = Balance::default().decel;
/// 每位玩家可同时叠加的 buff 数量上限。
pub const MAX_BUFFS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhoenixMark {
    pub amount: Fix64,
    pub expires_at: Fix64,
}

/// 每个玩家拥有的技能槽数量（= 全技能上限，用于等级数组宽度）。
const SKILL_SLOTS: usize = crate::MAX_SKILL_SLOTS;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KickKind {
    Contact = 0,
    BurningDash = 1,
    WindwalkCharge = 2,
}

/// 一次"踢击/撞击"窗口：原版 `ColliderScript::StartKick`。
/// 携带者的碰撞在有 Kick 起效期间会把撞到的人推开/造成伤害，然后消耗。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Kick {
    pub push_power: Fix64,
    pub push_time: Fix64,
    pub push_damage: Fix64,
    /// 剩余生效时间
    pub remaining: Fix64,
    pub kind: KickKind,
}

/// 强制位移状态（原版 `MoveScript.controllable=false + Givenvelocity`）。
///
/// 玩家被 `push(vel, time)` 后，这段时间内不计自走，只按 `vel` 移动；
/// 到期后恢复自走控制。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Control {
    /// 强制速度（单位 / 秒）
    pub vel: Vec2,
    /// 剩余时长（decay=true 时为名义上限，实际由速度衰减到阈值终止）
    pub remaining: Fix64,
    /// 098b 击退衰减模型（jr=Hr×(1-.96) 出处，D8）：每帧速度 ×0.9776（0.96^(5/9)，
    /// 098b 每 0.03s 步 ×0.96 换算到 1/60 步长），速度低于阈值自然停止。
    pub decay: bool,
}

/// S006 时光回溯快照（098c `GC` 存 `K/L/Q/S/U/w/Y/z/G/ev/Hr` + `Fn/gn/facing`）。
/// 我方等价：位置、HP、张力 `mana`、**动量**（`cur_vel` 自走 + `control` 强制位移）、硬体 `burning`；
/// `mana_keep` = 回溯时张力保留系数（`RR` 的 `.8-.1L`）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Rewind {
    pub pos: Vec2,
    pub hp: Fix64,
    pub mana: f64,
    pub mana_keep: f64,
    /// 动量（098c `Q/S`）：自走速度。
    pub cur_vel: Vec2,
    /// 击退/冲量分量（098c `Q−Y`）。
    pub kb_vel: Vec2,
    /// 强制位移状态（098c `Q/S/U/w` 的给定速度分量）。
    pub control: Option<Control>,
    /// 硬体状态（098c `Hr`）。
    pub burning: bool,
    pub remaining: Fix64,
}

/// 一个带计时器/强度的自效果。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Buff {
    pub kind: BuffKind,
    /// 剩余时长（秒）
    pub remaining: Fix64,
}

/// 各类 buff 的类型。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum BuffKind {
    /// 移速倍率（1 = 无增益；可叠加时取最大）。
    Speed(f64),
    /// 反弹护盾（C2）：有效期内把撞上的弹体/玩家镜向反射（无吸收）。
    Reflect,
    /// 隐身（视觉隐藏；不影响碰撞判定）。
    Stealth,
    /// 束缚：期间不能施法（原版 `DoSkill::GetTied`）。
    Tied,
    /// 疾跑/生命偷取（C1）：受击时返还一半伤害作回血，移速随累积回血量成长。
    Boost,
    /// S007 急行吸收窗口（098c KR）：期间吸收 50% 伤害转为移速（`Player::s007_absorb/s007_bonus`）。
    /// 移速 +35 本身由并存的 `Speed` buff 提供，本变体仅标记「吸收窗口 + 到期回落」。
    Haste,
    /// S008 陨石灼烧「烤肉饼」（098b nB，D7）：期间伤害输出 ×0.1（Gn 惩罚）、
    /// 自然回血禁疗（Nn 清零）；持续伤害来自命中处的灼烧场（Star 复用），非本 buff。
    Scorched,
    /// 熔岩靴激活（098b I00J-L，D8/M5）：熔岩上用天罚触发，窗口内熔岩伤 ×12.5%。
    LavaShield,
    /// 守护之盾充能窗口（098c I00H HC）：火球命中充能 → 天罚后 5s 受伤/击退减免
    /// （减免比例读佩戴者的 item_fx.smite_reduction / aegis_kb_reduction）。
    Aegis,
    /// 「肉饼」（098c 岩浆滚石 VB）：被滚石压过 → 移速 ×0.1。
    Pancake,
    /// 汲取·减速（B4-T）：移速 ×0.5（值=倍率）。
    Slow(f64),
    /// 汲取·削弱（B4-T）：伤害输出 ×0.5。
    Weakened,
    /// **S014A 汲取：平面移速转移**（正=给友军 / 负=抽敌人），单位同 `BASE_SPEED`。
    ///
    /// 098c `vc`：`gR(目标, hR(目标)±70)`（`Kr=70`，`hR/gR` = **移速**），并在 `(3+L)×jn` 秒后
    /// 由 `YB`(12902) 回调加回/扣回。我们用 buff 承担“临时修改 + 到期自动恢复”，语义等价。
    SpeedSteal(f64),
    /// **S019 红链命中队友/柱子**：施法者固定 +100 移速（098c `sc` 的 `gR(caster,hR+mr)`，`mr`=100），
    /// 固定 4s 后 `pc` 还原。独立于 `SpeedSteal`（同 variant 只会互相覆盖），平面相加；不受 `jn`/化身缩放。
    ChainSpeed(f64),
    /// **S014B 汲取·削弱：伤害成长/输出倍率乘子**（敌方 0.5 / 友方 1.1）。
    ///
    /// 098c `oc`：`Gn[目标] *= 0.5`（友军 `*=1.1`），到期 `yB`(12894) 回调 `Gn /= ve` 还原。
    GnMult(f64),
    /// 禁锢·沉默（B4-Y）：禁施法（可移动）。
    Silenced,
    /// 镜像分身（文档 C 栏）：生效期间施法者免疫锁链与减益（「否决锁链和负面效果」）。
    Mirror,
    /// **火法杖 7251 窗口**（098c `LC`，物品 `I00D`）：施放 nova（S001/S020/S021）时
    /// `if iV[$D] then call LC(ri,ii)` 开启 `4*jn` 秒窗口；窗口内发射的火球（S000）改走 `Eb`
    /// → 点燃总量 ×2.4、时长 `5*jn`（否则走 `ab`：基线总量、2.5s）。纯时间窗标记、非减益。
    FireStaffWindow,
    /// **平加移速窗口**（098c `gR(unit, hR(unit)+X)` + `LO(YB,…)` 归还）：如 S020 自身 +50、
    /// S021 队友 +60。与 [`BuffKind::Speed`]（**倍率**）与 [`BuffKind::SpeedSteal`]（平面但有符号、
    /// 可叠加语义）区分——此变体直接平加到 [`Player::base_speed`] 的 `flat` 项（不受倍率/物品缩放）。
    FlatSpeed(f64),
    /// S010 隐身与移速独立于其他技能的同类效果，由同一个风步时限控制。
    WindwalkStealth,
    WindwalkSpeed(f64),
}

impl Buff {
    pub fn new(kind: BuffKind, remaining: f64) -> Self {
        Buff {
            kind,
            remaining: Fix64::from_num(remaining),
        }
    }
}

impl BuffKind {
    fn same_variant(&self, other: &BuffKind) -> bool {
        // 仅按"种类"比对，不比较携带的数值（Speed / Shield 用值但不代表不同类）。
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    /// 是否为**减益**（负面效果）：镜像分身期间一律否决，且受 `jn[施法者]/jn[自己]` 影响。
    pub fn is_debuff(&self) -> bool {
        match self {
            BuffKind::Tied
            | BuffKind::Scorched
            | BuffKind::Pancake
            | BuffKind::Slow(_)
            | BuffKind::Weakened
            | BuffKind::Silenced => true,
            // 值相关：`GnMult < 1`（削弱）为减益；`SpeedSteal < 0`（抽敌移速）为减益。
            BuffKind::GnMult(k) => *k < 1.0,
            BuffKind::SpeedSteal(v) => *v < 0.0,
            _ => false,
        }
    }
}

/// T2 扇扫连射的发射状态（施法者上的持久发射器）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SweepState {
    pub dir: Vec2,
    pub bullet_speed: Fix64,
    pub damage: Fix64,
    /// 每发子弹的**射程**（距离；098c `Xc` 流射 = `1200·寿命` = `1000·(1+.1ei)`）。
    pub range: Fix64,
    /// 剩余要发射的弹数
    pub remaining: u32,
    /// 每发间隔（秒）
    pub cadence: f64,
    /// 每发角度步进（弧度）
    pub turn_step: f64,
    /// 距上次发射累计时间
    pub elapsed: f64,
    /// 上次发射的 id（用于归零判定，当前仅判断是否还有剩余）
    pub id: u32,
}

/// 单个玩家的确定性状态。
/// （物品栏引入 Vec 后不再 Copy；快照/帧同步路径均按引用或 clone 处理。）
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    /// 累计在技能升级上花费的金币（未用）

    pub id: u32,
    pub pos: Vec2,
    pub radius: Fix64,
    pub hp: Fix64,
    pub max_hp: Fix64,
    // 属性系统（speed_mult / armor_factor / spell_factor / kb_factor）已删除（2026-09-12）：
    // 098c 无点数购买属性机制；生命/移速/击退减免只由物品（item_fx）与 buff 决定。
    // 蓝量（mana/max_mana/mana_regen）已移除（PORT_098B_DECISIONS.md D3，无蓝量系统）。
    /// 当前移动目标点；`None` 表示本帧没有移动命令（停下来）。
    pub move_target: Option<Vec2>,
    /// TimeShift canceled the last movement order. Held input cannot restore it.
    pub(crate) awaiting_move_order_after_rewind: bool,
    /// 施法状态机（前摇 / 后摇 / 冷却 / 打断）
    pub caster: Caster,
    /// 各技能等级（索引 = SkillId::as_u32）
    pub skill_levels: [u32; SKILL_SLOTS],
    /// 最近一次伤害来源（用于击杀结算；None = 环境伤害）
    pub last_hit_by: Option<u32>,
    /// 强制位移（击退 / 冲锋 / 冲刺斩）。`None` = 处于自走控制中。
    pub control: Option<Control>,
    /// 本帧由场效应（引力场 / 回拉线 / 束缚等）累计的附加速度；每帧清零后由世界累加。
    pub pull: Vec2,
    /// 当前自走运动速度（单位 / 秒）。用于起步/刹停的加速度/减速度积分（平滑手感）。
    pub cur_vel: Vec2,
    /// 击退/冲量分量（098c `Q−Y` 中的 `Q−Y`）：与自走 `cur_vel` **并存相加**，逐帧**单独**衰减。
    /// 与 `control` 的区别：`control` 是**替换式**强制位移（冲刺/踢击）；`kb_vel` 与自走同时生效
    /// ⇒ 被击退时**仍能按移动命令走位**（可边走边滑/可操控，098c 语义）。
    pub kb_vel: Vec2,
    /// 统一 buff 槽（加速 / 护盾 / 隐身 / 束缚 / 疾跑等）。
    pub buffs: [Buff; MAX_BUFFS],
    pub(crate) phoenix_marks: Vec<PhoenixMark>,
    /// 098c `AC` **逐技能槽沉默**剩余时长（索引 = `SkillTree::index`）：>0 则该树技能不可施放。
    /// 时长 = `攻方S017等级 − 受害该树等级` 推导（详见 `world.rs` 双生弹线段处理）。
    pub silenced_trees: [Fix64; crate::skill::SkillTree::COUNT],
    /// 影身（C3）锚点：存在时再次施法影身可传送回该点（持久的特殊状态，非计时 buff）。
    pub shadow_anchor: Option<Vec2>,
    /// 影身记号的有效倒计时（C3 `maxshadowtime`）：到期自动传回锚点并清记号。
    pub shadow_window: Fix64,
    /// 正在生效的踢击/撞击窗口（冲锋 / 潜行踢 / 冲刺斩……）。
    pub kick: Option<Kick>,
    /// 疾跑/生命偷取累积量（C1）。boost 期间受击返还一半回血并把待返还量暂存于此，
    /// 结束后一次性把移速加成回落（原版 `boostnow`）。
    pub boost_soaked: Fix64,
    /// S007 急行：剩余可吸收伤害量（098c `sr=3+2×L`；仅 `Haste` 窗口内有效）。
    pub s007_absorb: Fix64,
    /// S007 急行：吸收伤害转化的移速平加累积（098c `Qr`，每点吸收 +15）。
    pub s007_bonus: Fix64,
    /// 幻象（C4）「待幻」状态：存在时表示已施放但尚未在点击处留下假身；
    /// 记录已过时间用于计算剩余假身时长。`None` = 未处于待幻。
    pub fake_active: Option<Fix64>,
    /// 二段闪（R1b）可用窗口：第一次闪后其内可再免冷却短闪一次。`None` = 无窗口。
    pub blink2_window: Option<Fix64>,
    /// 冲刺斩（R2b）激活中：无限时长 + 隐身直冲，直到玩家给出新的移动命令才解除（原版 `IdoDSWL`）。
    pub dash_active: bool,
    /// 冲刺斩的位移速度（单位 / 秒），`dash_active` 时按此直线移动。
    pub dash_vel: Vec2,
    /// S012 A「燃烧冲刺」（098c `Hr`）：冲刺期间为真；撞到**队友**触发 Burnout（熄灭）。
    pub burning: bool,
    /// S010 A「冲锋」状态（098c `fr`，由 `RB` 设、`DR` 清）：与 B 形态（风步 `Fr`）区分。
    pub charging: bool,
    /// S010 B「招架就绪」（098c `gr`）：风步期间为真；被攻击时刷新风步并互推；招架后 0.5s 恢复。
    pub parry_ready: bool,
    /// 招架冷却剩余秒（098c `NA`：0.5s 后恢复 `gr`）。
    pub parry_cd: Fix64,
    /// 瞬态（**不进快照**）：本 tick 与本人**接触的敌人** id，供招架判定（我们以「接触」代 098c 的「被近战攻击」）。
    pub contact_by_enemy: Option<u32>,
    /// S006 时光回溯（098c `GC`/`RR`）快照。
    pub rewind: Option<Rewind>,
    /// S020 灾变（098b MC）三级递进阶段：0→1→2 循环（每放一次 +1）；半径 300/300/400。
    pub catastrophe_stage: u8,
    /// 熔岩靴激活 CD（098b 25s；熔岩上用天罚触发，D8/M5）。随快照同步。
    pub lava_boot_cd: Fix64,
    /// S031「Link action」的 1s 冷却（098c `Arpm` L2 `acdn=1.0`；仅 Induce 施加）。
    pub chain_action_cd: Fix64,
    /// 098c 魔法张力值（D9）：出生 0、挨打回魔（受多少伤加多少）、无上限；
    /// 放大所受击退（公式 100+mana）。纯内部值，无 UI 蓝条。
    pub mana: f64,
    /// 098c 伤害成长（Gn，D9）：命中敌人 ×1.1 连乘、死亡/重轮重置 1.0；头顶显示点数。
    pub growth: f64,
    /// 回旋镖横向侧偏方向（098c ha 标志：每次施放翻转，左右弧线交替，D9 技能手感批）。
    pub boomerang_side: bool,
    /// 守护之盾充能（098c Ha 标志）：火球命中敌人后点亮；下次天罚消耗并获 5s 减伤窗口。
    pub aegis_charged: bool,
    /// 精通战斗快照（098c，D12.3/B1）：[生命vi, 远程xi, 时间ei]；profile 购买后 apply 进场。
    pub mastery: [u8; 3],
    /// 形态位（B4，按 SkillId 索引）：true=B 形态；配置期切换，对局内不换。
    pub forms: [bool; crate::MAX_SKILL_SLOTS],
    /// 冲撞·凤凰（B4-R）：凤凰冲刺剩余时长（>0 = 凤凰态，移动指令可转向）。
    pub phoenix_remaining: Fix64,
    /// 疾风步状态剩余时长（098c `Fr[unit]`，含 A 冲锋 / B 隐身两形态）：
    /// 凤凰态下若 `>0`，移动指令会额外发射凤凰弹（098c `UB` 的 `Fr[gX]` 分支）。
    pub windwalk_state: Fix64,
    /// 是否站在冰面上（冰面批：世界每帧写入；滑行 + 免岩浆）。
    pub on_ice: bool,
    /// 队伍号（098c cn[]，B2）：默认 = 自己 id（FFA，各为一队）；分队模式由开局配置覆写。
    /// 技能只命中异队；碰撞/岩浆等物理与队伍无关。
    pub team: u8,
    /// 复活调度（模式 2 DM 4s / 模式 5 LMS 受害者 3s，B3）。
    pub respawn_at: Option<Fix64>,
    /// Doom（098c 国王模式：弑王者所在队伍 −**10** HP/s，B3b）。
    /// 098c `In[i] = In[i] - 1.`（`In` 单位 = 每 0.1s，×10 = /s ⇒ −10 HP/s），
    /// 持续 **50 s** 后由 `II` 恢复（`In[i] = In[i] + 1.`）。
    pub doom: f64,
    /// Doom 剩余时长（098c `LO(function II, 50, ...)`）。
    pub doom_remaining: Fix64,
    /// 时长标量（098c jn：化身 ×1.2；B3）。
    pub dur_mult: f64,
    /// 受伤倍率（098c hn：国王 ×0.9，B3b）。
    pub dmg_taken_mult: f64,
    /// 岩浆受伤倍率（098c To：国王 ×0.9，B3b）。
    pub lava_taken_mult: f64,
    /// 角色击退系数（098c `Hn` 中**角色施加**的那一份，默认 1.0 = 受 100% 击退）：
    /// 化身 `Hn /= (n/1.5)` → `role_kb_mult = 1.5/n`（少受击退）。
    /// 与物品/精通减免乘法合成，见 [`Self::effective_kb_reduction`]。
    pub role_kb_mult: f64,
    /// 角色生命恢复倍率（098c `In`：化身 `In *= (1 + n/2)`，默认 1.0）。
    pub role_regen_mult: f64,
    /// 持有的物品（098b 6 格；随快照/配置同步）。
    pub items: Vec<crate::item::ItemId>,
    /// 物品聚合效果（items 变更时由 [`Self::recompute_item_fx`] 重算）。
    pub item_fx: crate::item::ItemEffects,
    /// 潜行踢·连推（E2b）：撞障碍后需延迟重新踢击的时间；`None` = 无待重踢。
    pub ricochet_pending: Option<Fix64>,
    /// 潜行踢·连推：碰撞障碍时重放的踢击参数。
    pub ricochet_kick: Option<Kick>,
    /// 潜行踢·连推：可重踢的总窗口剩余时间（撞障碍后递减）。
    pub ricochet_window: Fix64,
    /// 扇扫连射（T2）：正在进行的依次发射状态。`None` = 未在发射。
    pub sweep: Option<SweepState>,
    /// 蓄力跳弹（T3b）累计的额外伤害（每命中 +0.3，miss 归零）。
    pub damageplus: f64,
    /// 固定数组实现的 shift 指令队列（保持 `Player` 为 Copy）。
    pub cmd_buf: [Cmd; MAX_CMDS],
    pub cmd_head: usize,
    pub cmd_len: usize,
    pub alive: bool,
}

impl Player {
    pub fn new(id: u32, pos: Vec2, radius: Fix64) -> Self {
        let max_hp = Fix64::from_num(MAX_HP);
        Player {
            id,
            forms: [false; crate::MAX_SKILL_SLOTS],
            on_ice: false,
            phoenix_remaining: Fix64::ZERO,
            windwalk_state: Fix64::ZERO,
            team: id as u8,
            respawn_at: None,
            doom: 0.0,
            doom_remaining: Fix64::ZERO,
            dur_mult: 1.0,
            dmg_taken_mult: 1.0,
            lava_taken_mult: 1.0,
            role_kb_mult: 1.0,
            role_regen_mult: 1.0,
            pos,
            radius,
            hp: max_hp,
            max_hp,
            move_target: None,
            awaiting_move_order_after_rewind: false,
            caster: Caster::new(),
            skill_levels: [1; SKILL_SLOTS],
            last_hit_by: None,
            control: None,
            pull: Vec2::ZERO,
            cur_vel: Vec2::ZERO,
            kb_vel: Vec2::ZERO,
            buffs: [Buff::new(BuffKind::Speed(1.0), 0.0); MAX_BUFFS],
            phoenix_marks: Vec::new(),
            silenced_trees: [Fix64::ZERO; crate::skill::SkillTree::COUNT],
            shadow_anchor: None,
            shadow_window: Fix64::ZERO,
            kick: None,
            boost_soaked: Fix64::ZERO,
            s007_absorb: Fix64::ZERO,
            s007_bonus: Fix64::ZERO,
            fake_active: None,
            blink2_window: None,
            dash_active: false,
            burning: false,
            charging: false,
            parry_ready: false,
            parry_cd: Fix64::ZERO,
            contact_by_enemy: None,
            dash_vel: Vec2::ZERO,
            rewind: None,
            catastrophe_stage: 0,
            lava_boot_cd: Fix64::ZERO,
            chain_action_cd: Fix64::ZERO,
            mana: 0.0,
            growth: 1.0,
            boomerang_side: false,
            aegis_charged: false,
            mastery: [0, 0, 0],
            items: Vec::new(),
            item_fx: crate::item::aggregate(&[]),
            ricochet_pending: None,
            ricochet_kick: None,
            ricochet_window: Fix64::ZERO,
            sweep: None,
            damageplus: 0.0,
            cmd_buf: [Cmd::Cast(crate::skill::SkillId::Boost, None); MAX_CMDS],
            cmd_head: 0,
            cmd_len: 0,
            alive: true,
        }
    }

    /// 该玩家某技能的等级。
    pub fn skill_level(&self, id: SkillId) -> u32 {
        self.skill_levels[id.as_u32() as usize]
    }

    /// 设置某技能等级（用于学习阶段购买升级）。
    pub fn set_skill_level(&mut self, id: SkillId, level: u32) {
        self.skill_levels[id.as_u32() as usize] = level;
    }

    // ---- 强制位移（受力） ----

    /// 立即进入强制位移：以 `vel` 移动 `time` 秒（覆盖旧状态；原版 `GetPushed`）。
    /// `inf` 用于无限时长（冲刺斩等），用 `true` 表示不设到期。
    pub fn push(&mut self, vel: Vec2, time: f64) {
        self.control = Some(Control {
            vel,
            remaining: Fix64::from_num(time),
            decay: false,
        });
    }

    /// 098c `mI`/`KI` 击退：初速按有效击退减免缩放，**累加**到 [`Self::kb_vel`]（与自走并存相加），
    /// 逐帧 ×0.9776（普通）/ ×0.98^(5/9)（冰）衰减至自然停止（`tick_buffs` 中处理）。
    /// 与 [`Self::push`] 的区别：`push` 是**替换式**强制位移；击退与自走**同源** ⇒ 被击退时**仍能走位**。
    pub fn push_knockback(&mut self, vel: Vec2) {
        // 初速按有效击退减免缩放（attr+物品取 max，D8）。
        let v0 = vel.length() * Fix64::from_num(1.0 - self.effective_kb_reduction());
        let dir = if vel.length_squared() > Fix64::ZERO { vel.normalized() } else { Vec2::new(Fix64::ONE, Fix64::ZERO) };
        // 098c `Q += LI·dir`：加进同一速度（可叠加、可边走边滑）。
        self.kb_vel += dir * v0;
    }

    /// 是否正处于强制位移（不受自走控制）。
    pub fn in_control(&self) -> bool {
        self.control.is_some()
    }

    // ---- Buff 工具 ----

    /// 加一个 buff（同种刷新 / 取更久者，覆盖到一个空闲槽；无空槽则忽略）。
    /// 098c `jn`（**状态时长倍率**）：怀表 `I00M`/`I00N` → 1.15/1.25，其余 1.0。
    /// JASS `war3map.j`：所有技能时长都乘 `jn[自己]`（自身增益）或 `jn[施法者]/jn[目标]`（敌方减益）。
    pub fn jn(&self) -> f64 {
        self.item_fx.buff_dur_mult.max(1.0)
    }

    /// 加一个 buff（**自身/同队增益**）：时长 × `jn[自己]`（098c `(2.6+…)*jn[ri]` 等）。
    /// 敌方减益请用 [`Self::add_debuff`]（需传入施法者的 `jn`）。
    pub fn add_buff(&mut self, kind: BuffKind, remaining: f64) {
        let mult = if kind.is_debuff() { 1.0 } else { self.jn() };
        self.add_buff_scaled(kind, remaining * mult);
    }

    /// 写入一个**不随 `jn`/化身时长缩放**的增益（098c `sc`→`pc` 的固定 4s 移速）。
    pub fn add_buff_fixed(&mut self, kind: BuffKind, secs: f64) {
        self.add_buff_fix(kind, Fix64::from_num(secs));
    }

    /// 由 `source_jn` 的施法者施加的**减益**：时长 × `jn[施法者] / jn[自己]`
    /// （098c `jn[Vv[源]]/jn[Vv[目标]]`，如 S017 `(4+.25L)*jn[Zc]/jn[id]`；带怀表的目标受减益更短）。
    pub fn add_debuff(&mut self, kind: BuffKind, remaining: f64, source_jn: f64) {
        let mult = source_jn / self.jn();
        self.add_buff_scaled(kind, remaining * mult);
    }

    /// 统一的 buff 写入：镜像分身期间否决减益；化身 `dur_mult` 对增益/减益均生效。
    fn add_buff_scaled(&mut self, kind: BuffKind, remaining: f64) {
        // 镜像分身（C 栏）：期间「否决锁链和负面效果」——束缚与各类减益一律不生效。
        if self.has_buff(BuffKind::Mirror) && kind.is_debuff() {
            return;
        }
        let adjusted = remaining * self.dur_mult;
        self.add_buff_fix(kind, Fix64::from_num(adjusted));
    }

    fn add_buff_fix(&mut self, kind: BuffKind, remaining: Fix64) {
        // 若已有同类，取更长的剩余时间刷新。
        for slot in self.buffs.iter_mut() {
            if slot.remaining > Fix64::ZERO && slot.kind.same_variant(&kind) {
                if remaining > slot.remaining {
                    slot.remaining = remaining;
                }
                // 刷新时同时更新数值（如新的护盾量/移速）。
                slot.kind = kind;
                return;
            }
        }
        // 覆盖第一个空闲槽。
        for slot in self.buffs.iter_mut() {
            if slot.remaining <= Fix64::ZERO {
                *slot = Buff { kind, remaining };
                return;
            }
        }
    }

    /// 清空全部 buff。
    pub fn clear_buffs(&mut self) {
        self.phoenix_marks.clear();
        for slot in self.buffs.iter_mut() {
            *slot = Buff::new(BuffKind::Speed(1.0), 0.0);
        }
    }

    /// 清除全部**减益** buff（098c S006 时光回溯 tooltip「Dispels link and negative buffs」）。
    pub fn clear_debuffs(&mut self) {
        self.phoenix_marks.clear();
        // The S017 B slot lock is tracked outside the timed buff array.
        self.silenced_trees.fill(Fix64::ZERO);
        for slot in self.buffs.iter_mut() {
            if slot.remaining > Fix64::ZERO && slot.kind.is_debuff() {
                slot.remaining = Fix64::ZERO;
            }
        }
    }

    pub(crate) fn apply_phoenix_cast_tension(&mut self) {
        if !self.phoenix_marks.is_empty() {
            let extra: Fix64 = self.phoenix_marks.iter().map(|mark| mark.amount).sum();
            self.mana += extra.to_num::<f64>();
        }
    }

    /// 移除某种 buff（幂等）。
    pub fn remove_buff(&mut self, kind: BuffKind) {
        for slot in self.buffs.iter_mut() {
            if slot.remaining > Fix64::ZERO && slot.kind.same_variant(&kind) {
                slot.remaining = Fix64::ZERO;
            }
        }
    }

    /// 是否存在某种 buff。
    pub fn has_buff(&self, kind: BuffKind) -> bool {
        self.buffs
            .iter()
            .any(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&kind))
    }

    /// 是否处于「镜像分身」无敌窗口：期间免疫锁链与一切减益（文档「否决锁链和负面效果」）。
    pub fn mirror_immune(&self) -> bool {
        self.has_buff(BuffKind::Mirror)
    }

    /// 取某种 buff 的第一个（用于读强度，如护盾剩余量）。
    pub fn buff_value(&self, kind: BuffKind) -> f64 {
        self.buffs
            .iter()
            .find(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&kind))
            .map(|b| match b.kind {
                BuffKind::Speed(v) => v,
                _ => 0.0,
            })
            .unwrap_or(0.0)
    }

    /// 是否隐身。
    pub fn stealth(&self) -> bool {
        self.has_buff(BuffKind::Stealth) || self.has_buff(BuffKind::WindwalkStealth)
    }

    /// 用已计算的风步时限替换两个增益，招架封顶时也允许缩短剩余时间。
    pub(crate) fn set_windwalk_buffs(&mut self, speed: f64) {
        self.remove_buff(BuffKind::WindwalkStealth);
        self.remove_buff(BuffKind::WindwalkSpeed(0.0));
        self.add_buff_fix(BuffKind::WindwalkStealth, self.windwalk_state);
        self.add_buff_fix(BuffKind::WindwalkSpeed(speed), self.windwalk_state);
    }

    /// 结束疾风步/风步状态（S010 A 冲锋 / B 隐身）：清隐身、风步计时、冲锋标志、
    /// 招架就绪/冷却，以及风步附带的移速 buff。
    ///
    /// 098c：疾风步期间**施放其它技能**会提前结束风步（隐身随之消失），而非只等
    /// 计时回调 `AA` 到期。`handle_casts`/`step_command_queue` 在施法**成功**时调用
    /// 本方法；若施放的正是疾风步/冲锋本身，其效果结算时会重新挂上，等于刷新。
    ///
    /// 风步使用专属增益，提前结束时保留其他技能的移速和隐身。
    pub fn end_windwalk(&mut self) {
        if self.kick.is_some_and(|kick| kick.kind == KickKind::WindwalkCharge) {
            self.kick = None;
        }
        self.windwalk_state = Fix64::ZERO;
        self.charging = false;
        self.parry_ready = false;
        self.parry_cd = Fix64::ZERO;
        self.remove_buff(BuffKind::WindwalkStealth);
        self.remove_buff(BuffKind::WindwalkSpeed(0.0));
    }

    pub(crate) fn tick_windwalk(&mut self, dt: Fix64) {
        if self.windwalk_state > Fix64::ZERO {
            if self.windwalk_state <= dt {
                self.end_windwalk();
            } else {
                self.windwalk_state -= dt;
            }
        }
    }

    pub(crate) fn end_windwalk_for_cast(&mut self, skill: crate::skill::SkillId) {
        // 098c uC/WB 保留风步 B（Fr）；风步 A（fr）仍按原有施法规则结束。
        if skill != crate::skill::SkillId::S012 || !self.form_of(skill) || self.charging {
            self.end_windwalk();
        }
    }

    /// Drop the burning dash's remaining contact hit. Each exit handles its own momentum.
    pub(crate) fn end_burning_dash(&mut self) {
        if self.kick.is_some_and(|kick| kick.kind == KickKind::BurningDash) {
            self.kick = None;
        }
        self.burning = false;
    }

    /// 是否被束缚（不能施法）。
    pub fn tied(&self) -> bool {
        self.has_buff(BuffKind::Tied)
    }

    /// S008 灼烧期间禁疗（098b nB 的 `Nn=0`）——自然回血 tick 前查询。
    pub fn healing_blocked(&self) -> bool {
        self.buffs.iter().any(|b| b.remaining > Fix64::ZERO && b.kind == BuffKind::Scorched)
    }

    /// 该技能是否使用 B 形态（B4）。
    #[inline]
    pub fn form_of(&self, id: crate::skill::SkillId) -> bool {
        self.forms.get(id.as_u32() as usize).copied().unwrap_or(false)
    }

    /// 精通带来的击退减免（098c `Hn`，kf L12917 / 原版说明「每级精通减少 2.5% 击退」）：
    /// `0.025 × lf`，`lf` = 三精通（生命/远程/时间）总级数；背包不计。
    /// 098c 公式 `Hn = Hn_base × (1-0.025×lf)` 无显式上限（lf 上限 9 → 最多 -22.5%）。
    pub fn mastery_kb_reduction(&self) -> f64 {
        0.025 * (self.mastery[0] + self.mastery[1] + self.mastery[2]) as f64
    }

    /// 有效受击退减免：物品（头盔）与精通级数乘法合成
    /// （098c kf L12917：每级精通 Hn ×(1-0.025×lf)，lf=三精通总级数）。
    pub fn effective_kb_reduction(&self) -> f64 {
        let base = self.item_fx.kb_resist_frac;
        1.0 - (1.0 - base) * (1.0 - self.mastery_kb_reduction()) * self.role_kb_mult
    }

    /// 攻击方伤害输出系数（098c Gn，D9）：= 伤害成长 × 灼烧惩罚。
    /// 成长：命中敌人 ×1.1 连乘（`on_dealt_damage`）；灼烧「烤肉饼」期间临时 ×0.1。
    pub fn gn_factor(&self) -> f64 {
        // 缠绕（B4-Y）：被禁锢期间输出 ÷3（098c wc Hn/3）
        let tied = if self.has_buff(BuffKind::Tied) { 1.0 / 3.0 } else { 1.0 };
        let weakened = if self.has_buff(BuffKind::Weakened) { 0.5 } else { 1.0 };
        // 汲取·削弱（S014B）：`Gn *= k`（敌方 .5 / 友方 1.1）；buff 到期自然恢复（等价 `yB` 的 `Gn/=ve`）。
        let gn_mult: f64 = self
            .buffs
            .iter()
            .filter(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&BuffKind::GnMult(1.0)))
            .fold(1.0, |acc, b| match b.kind {
                BuffKind::GnMult(k) => acc * k,
                _ => acc,
            });
        self.growth * tied * weakened * gn_mult * if self.healing_blocked() { 0.1 } else { 1.0 }
    }

    /// 沉默（B4-Y）：禁施法但可移动。
    /// 注：098c 的 `AC` 是**逐技能槽**（`silenced_trees`）；本全局位保留给其它/旧路径。
    pub fn silenced(&self) -> bool {
        self.has_buff(BuffKind::Silenced)
    }

    /// 某技能树当前是否被 `AC` 沉默（098c 逐槽）。
    pub fn tree_silenced(&self, tree: crate::skill::SkillTree) -> bool {
        self.silenced_trees[tree.index()] > Fix64::ZERO
    }

    /// 命中敌人后的伤害成长（098c：Gn ×= 1.1，D9 批次1）。
    pub fn on_dealt_damage(&mut self) {
        self.growth *= 1.1;
    }

    /// 反弹护盾是否激活。
    pub fn shield(&self) -> bool {
        self.has_buff(BuffKind::Reflect)
    }

    /// 反弹护盾剩余时长。
    pub fn shield_remaining(&self) -> f64 {
        self.buffs
            .iter()
            .find(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&BuffKind::Reflect))
            .map(|b| b.remaining.to_num::<f64>())
            .unwrap_or(0.0)
    }

    // ---- 每帧推进 ----

    /// 本帧移动速度（自走速度 × 属性移速倍率 × 移速 buff 倍率 × 物品平加）。
    #[inline]
    fn base_speed(&self) -> Fix64 {
        let mut mult = self.buff_value(BuffKind::Speed(1.0)).max(1.0);
        // 「肉饼」（B4 岩浆滚石）：移速 ×0.1
        if self.has_buff(BuffKind::Pancake) {
            mult *= 0.1;
        }
        // 汲取·减速（B4-T）：移速 ×0.5
        if self.has_buff(BuffKind::Slow(0.5)) {
            mult *= 0.5;
        }
        // 物品平加/惩罚（war3 口径，M3）：速度之靴 +20 等、头盔/斗篷 -5 等。
        // S007 急行吸收转化移速（098c `Qr`，每点吸收 +15），仅 `Haste` 窗口内生效。
        let s007_flat = if self.has_buff(BuffKind::Haste) {
            self.s007_bonus.to_num::<f64>()
        } else {
            0.0
        };
        let flat = self.item_fx.speed_add - self.item_fx.speed_penalty + s007_flat;
        // 汲取（S014A）：**平面**移速转移（可正可负）；buff 到期自动恢复（等价 098c `YB` 归还）。
        let steal: f64 = self
            .buffs
            .iter()
            .filter(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&BuffKind::SpeedSteal(0.0)))
            .map(|b| match b.kind {
                BuffKind::SpeedSteal(v) => v,
                _ => 0.0,
            })
            .sum();
        // 平加移速（098c `hR+X`）：S020 自身 +50 / S021 队友 +60——与倍率项分离，不受物品/倍率缩放。
        let flat_speed: f64 = self
            .buffs
            .iter()
            .filter(|b| b.remaining > Fix64::ZERO)
            .map(|b| match b.kind {
                BuffKind::FlatSpeed(v) | BuffKind::WindwalkSpeed(v) => v,
                _ => 0.0,
            })
            .sum();
        // S019 红链命中队友/柱子：施法者固定 +100 移速（098c `sc`，`mr`=100）。与 `SpeedSteal` 独立相加。
        let chain_speed: f64 = self
            .buffs
            .iter()
            .filter(|b| b.remaining > Fix64::ZERO && b.kind.same_variant(&BuffKind::ChainSpeed(0.0)))
            .map(|b| match b.kind {
                BuffKind::ChainSpeed(v) => v,
                _ => 0.0,
            })
            .sum();
        (Fix64::from_num(BASE_SPEED) + Fix64::from_num(flat + steal + chain_speed + flat_speed)) * Fix64::from_num(mult)
    }

    /// 测试用：当前基础移速（含物品平加）。
    pub fn base_speed_for_test(&self) -> Fix64 {
        self.base_speed()
    }

    /// 无目标刹停辅助：速度向 0 收敛，单帧最多削 `max_delta`。
    fn brake(v: Vec2, max_delta: Fix64) -> Vec2 {
        let len = v.length();
        if len <= max_delta {
            Vec2::ZERO
        } else {
            v - v.normalized() * max_delta
        }
    }

    /// 依据"朝目标直线前进 + 加速度/减速度 + 附加速度"推进一帧的位移（整个速度合成模型）。
    ///
    /// 自走不是瞬到满速，而是用 [`Self::cur_vel`] 做**渐加速起步 / 渐减速刹停**（平滑手感）：
    /// - 有移动目标 → `cur_vel` 朝目标方向的期望速度以 `ACCEL` 逼近。
    /// - 无移动目标（或前摇期间被清目标）→ `cur_vel` 以 `DECEL` 逐渐减速到 0。
    /// - 一帧内可到达目标 → 直接落点并清零速度（自然成为刹停）。
    ///
    /// 强制位移（`control`）期间不走自走，只按 `control.vel` 定速并重置自走惯性。
    /// `pull`（力场附加）恒叠加到位移。
    pub fn step_velocity(&mut self, dt: Fix64) {
        if !self.alive {
            return;
        }
        // 禁锢·缠绕（B4-Y）：定身——清除自走目标（击退/强制位移仍生效）。
        if self.tied() {
            self.move_target = None;
        }
        // 0) 冲刺斩：无限时长直线冲刺，优先级最高（直到新移动命令解除）。
        if self.dash_active {
            self.cur_vel = Vec2::ZERO;
            self.pos += self.dash_vel * dt;
            self.pos += self.kb_vel * dt;
            self.pos += self.pull * dt;
            return;
        }
        // 1) 强制位移：定格速推进，重置自走惯性。
        if self.control.is_some() {
            let vel = self.control.as_ref().unwrap().vel;
            self.cur_vel = Vec2::ZERO;
            self.pos += vel * dt;
            self.pos += self.kb_vel * dt;
            self.pos += self.pull * dt;
            return;
        }
        // 2) 自走（前摇期间禁止：清目标使其自然减速停下）。
        if self.caster.is_windup() {
            self.move_target = None;
        }
        let target_vel = self.base_speed();
        match self.move_target {
            Some(target) => {
                let to_target = target - self.pos;
                // 若一帧的当前速度足够到达目标 → 落点并刹停（自然结束）。
                // 冰面（D14）：不吸附——清 move_target、保留当前速度，动量自然滑过目标点，
                // 由冰面摩擦（×0.98/帧）滑停（098c 移动命令完成后的语义）。
                let step = self.cur_vel.length() * dt;
                if to_target.length_squared() <= step * step {
                    if self.on_ice {
                        self.move_target = None;
                    } else {
                        self.pos = target;
                        self.move_target = None;
                        self.cur_vel = Vec2::ZERO;
                    }
                } else {
                    let dir = to_target.normalized();
                    let desired = dir * target_vel;
                    // 冰面（B5/冰面批）：抓地力 ×0.25 → 转向/加速迟钝（098c 冰面 0.98 阻尼语义）
                    let accel = if self.on_ice { ACCEL * 0.25 } else { ACCEL };
                    self.cur_vel = move_toward(self.cur_vel, desired, Fix64::from_num(accel) * dt);
                }
            }
            None => {
                // 无目标：渐减速到 0。
                // 修正（D9 批次2 回退）：摩擦滑行参数（098c ov=0.96/0.985）属于冰面 -ice 模式
                // 与 TimeShift 的特定状态，误用到了普通地面导致按 S 停不下来。
                // 普通地面恢复受控立刹（用户实测确认自然）。
                // 冰面（D14）：乘法摩擦 ×0.98/帧（098c 原参数）——到达清除目标后带着
                // 动量自然滑过、滑停（约 0.3 秒衰减到 12%，滑距 ≈ 速度×50 帧）。
                if self.on_ice {
                    self.cur_vel = self.cur_vel * Fix64::from_num(ICE_DECAY_PER_FRAME);
                } else {
                    self.cur_vel = Self::brake(self.cur_vel, Fix64::from_num(DECEL) * dt);
                }
            }
        }
        self.pos += self.cur_vel * dt;
        // 击退/冲量分量（098c `Q−Y`）：与自走**并存相加** ⇒ 被击退时可边走边滑。
        self.pos += self.kb_vel * dt;
        // 附加速度（力场）永远叠加。
        self.pos += self.pull * dt;
    }

    /// 推进统一 buff 计时（到期回收），并推进强制位移/踢击的剩余时长。
    pub fn tick_buffs(&mut self, dt: Fix64) {
        self.chain_action_cd = (self.chain_action_cd - dt).max(Fix64::ZERO);
        let eps = Fix64::from_num(1.0 / 65536.0);
        for b in self.buffs.iter_mut() {
            if b.remaining > Fix64::ZERO {
                b.remaining = (b.remaining - dt).max(Fix64::ZERO);
                // 定点残差防护：小于极小阈值视为已到期（避免 0 附近残留一个极小正值永不归零）。
                if b.remaining < eps {
                    b.remaining = Fix64::ZERO;
                }
            }
        }

        // 098c `AC` 逐技能槽沉默计时。
        for s in self.silenced_trees.iter_mut() {
            if *s > Fix64::ZERO {
                *s = (*s - dt).max(Fix64::ZERO);
                if *s < eps {
                    *s = Fix64::ZERO;
                }
            }
        }

        // 强制位移计时（仅 `push` 恒速：`push_knockback` 已改用 kb_vel，不再走此处）
        let mut stop_control = false;
        let mut control_vel = Vec2::ZERO;
        if let Some(c) = &mut self.control {
            control_vel = c.vel;
            c.remaining = (c.remaining - dt).max(Fix64::ZERO);
            if c.remaining < eps {
                stop_control = true;
            }
        }
        if stop_control {
            // 098c `CR`：S012A 冲刺正常结束（非撞人/撞墙）时 Q=.2Q，保留 20% 余速。
            if self.burning {
                self.cur_vel = control_vel * Fix64::from_num(0.2);
            }
            self.control = None;
        }
        // 击退/冲量分量衰减（098c `Q=(Q−Y)*0.96+Y`）：普通每帧 ×0.96^(5/9)、冰面 ×0.98^(5/9)，
        // 低于 5 单位/秒视为停止。只衰减 kb_vel，**不影响自走** cur_vel。
        if self.kb_vel != Vec2::ZERO {
            let f = if self.on_ice { ICE_DECAY_PER_FRAME } else { W098B_KB_DECAY_PER_FRAME };
            self.kb_vel = self.kb_vel * Fix64::from_num(f);
            if self.kb_vel.length() < Fix64::from_num(5.0) {
                self.kb_vel = Vec2::ZERO;
            }
        }
        // 踢击窗口计时
        if let Some(k) = &mut self.kick {
            k.remaining = (k.remaining - dt).max(Fix64::ZERO);
            if k.remaining < eps {
                self.kick = None;
            }
        }
        // 影身记号倒计时：到期自动回归锚点（原版 `BackToShadow`）
        if let Some(anchor) = self.shadow_anchor {
            self.shadow_window = (self.shadow_window - dt).max(Fix64::ZERO);
            if self.shadow_window < eps {
                // 自动回归：传回记号点，清记号与清移动目标
                self.pos = anchor;
                self.shadow_anchor = None;
                self.shadow_window = Fix64::ZERO;
                self.move_target = None;
            }
        }
        // 幻象「待幻」超时失效
        if let Some(t) = &mut self.fake_active {
            *t = (*t - dt).max(Fix64::ZERO);
            if *t < eps {
                self.fake_active = None;
            }
        }
        // 二段闪窗口计时（到期失效）
        if let Some(t) = &mut self.blink2_window {
            *t = (*t - dt).max(Fix64::ZERO);
            if *t < eps {
                self.blink2_window = None;
            }
        }
        // 潜行踢·连推（E2b）：总窗口倒计时；撞障碍后 delay 结束则重新踢击。
        if self.ricochet_window > Fix64::ZERO {
            self.ricochet_window = (self.ricochet_window - dt).max(Fix64::ZERO);
            if let Some(t) = &mut self.ricochet_pending {
                *t = (*t - dt).max(Fix64::ZERO);
                if *t < eps {
                    let pending_kick = self.ricochet_kick; // Copy
                    if let Some(k) = pending_kick {
                        self.kick = Some(k);
                        self.add_buff(BuffKind::Stealth, self.ricochet_window.to_num::<f64>().max(0.1));
                    }
                    self.ricochet_pending = None;
                }
            }
            if self.ricochet_window < eps {
                self.ricochet_window = Fix64::ZERO;
                self.ricochet_pending = None;
                self.ricochet_kick = None;
            }
        }
        // 注：冲刺斩不靠计时到期，而是由「玩家给出新的移动命令」触发解除（见 world.step）。
    }

    /// 清空本帧的附加速度（世界在每帧移动前清零）。
    pub fn reset_pull(&mut self) {
        self.pull = Vec2::ZERO;
    }

    /// 应用玩家属性（4.6b 派生）：按相加系数重设最大生命（保持当前血比）与移速倍率。
    /// 确定性纯函数（只依赖属性）；跨局/跨端一致地在 `teardown_round_end` 或重置时调用。
    /// 重算物品聚合效果（items 变更后调用）。
    pub fn recompute_item_fx(&mut self) {
        self.item_fx = crate::item::aggregate(&self.items);
    }

    /// 同步持有物品（学习期购买/升级后由档案下发；M3）。
    /// 只重算聚合效果；生命落账由 [`Self::refresh_derived`] 统一处理（顺序：先本函数再 refresh_derived）。
    pub fn set_items(&mut self, items: &[crate::item::ItemId]) {
        self.items = items.to_vec();
        self.recompute_item_fx();
    }

    /// 把「档案中的可同步战斗字段」应用到世界玩家：技能等级 / 精通 / 形态 / 物品，并重算派生。
    ///
    /// 局间配置同步（学习阶段 → 下一局）后，各端必须用**同源的 `meta.profiles`** 覆盖
    /// `world.players`。此前只同步了技能等级与物品，漏了精通与形态 —— 而这两项会在本机
    /// 直接写 `world.players`（成长页买精通、`b` 键/单击切形态），只经 `PlayerConfig`
    /// 进 `meta.profiles`、不回灌世界；且 `reset_round`/`reset_state` 都保留它们，
    /// 于是第二局起两端 `state_hash` 不一致（desync）。
    pub fn apply_profile_sync(&mut self, profile: &crate::meta::PlayerProfile) {
        self.team = profile.team;
        for i in 0..self.skill_levels.len().min(profile.skill_levels.len()) {
            self.skill_levels[i] = profile.skill_levels[i];
        }
        self.mastery = [profile.mastery.life, profile.mastery.range, profile.mastery.time];
        for i in 0..self.forms.len().min(profile.forms.len()) {
            self.forms[i] = profile.forms[i];
        }
        self.set_items(&profile.items);
        self.refresh_derived();
    }

    /// 派生战斗数值：最大生命 = 基础 `MAX_HP` + 物品生命加成（保持当前血比）。
    /// 098c 无点数购买属性；生命/移速只由物品与 buff 决定。确定性纯函数，跨局/跨端一致。
    pub fn refresh_derived(&mut self) {
        let ratio = if self.max_hp > Fix64::ZERO {
            self.hp / self.max_hp
        } else {
            Fix64::ONE
        };
        self.max_hp = (Fix64::from_num(MAX_HP) + Fix64::from_num(self.item_fx.hp_add))
            .max(Fix64::from_num(1));
        self.hp = (self.max_hp * ratio).max(Fix64::from_num(1));
    }

    /// 新一轮开始时重置回合相关状态（保留 id / pos / 技能等级 / 半径）。
    /// 注意：保留 `max_hp`（由属性派生，跨局保留）；这里只恢复满血。
    // 蓝量方法（regen_mana/spend_mana）已随无蓝量系统移除（PORT_098B_DECISIONS.md D3）。
    pub fn reset_state(&mut self) {
        self.rewind = None;
        self.catastrophe_stage = 0;
        self.mana = 0.0; // 098c 出生魔法 0（D9）
        self.growth = 0.5; // 098c XI：每轮开局/重生 Gn ×0.5（净效果 0.5）
        self.boomerang_side = false;
        self.hp = self.max_hp;
        self.alive = true;
        self.last_hit_by = None;
        self.control = None;
        self.pull = Vec2::ZERO;
        self.cur_vel = Vec2::ZERO;
        self.kb_vel = Vec2::ZERO;
        self.move_target = None; // 清掉上一轮的移动目标，避免新轮继续移动
        self.awaiting_move_order_after_rewind = false;
        self.clear_buffs();
        self.silenced_trees.fill(Fix64::ZERO);
        self.kick = None;
        self.shadow_anchor = None;
        self.shadow_window = Fix64::ZERO;
        self.boost_soaked = Fix64::ZERO;
        self.s007_absorb = Fix64::ZERO;
        self.s007_bonus = Fix64::ZERO;
        self.fake_active = None;
        self.blink2_window = None;
        self.dash_active = false;
        self.dash_vel = Vec2::ZERO;
        self.ricochet_pending = None;
        self.ricochet_kick = None;
        self.ricochet_window = Fix64::ZERO;
        self.sweep = None;
        self.damageplus = 0.0;
        self.cmd_head = 0;
        self.cmd_len = 0;
        // 回合瞬态：避免上一局末触发的效果泄漏进下一局
        // （熔岩靴激活 CD / 凤凰态 / 潜行吸血 CD / 守护充能 / 复活调度 / 冰面标记）。
        self.lava_boot_cd = Fix64::ZERO;
        self.chain_action_cd = Fix64::ZERO;
        self.phoenix_remaining = Fix64::ZERO;
        self.end_windwalk();
        self.end_burning_dash();
        self.role_kb_mult = 1.0;
        self.role_regen_mult = 1.0;
        self.aegis_charged = false;
        self.respawn_at = None;
        self.doom = 0.0;
        self.doom_remaining = Fix64::ZERO;
        self.on_ice = false;
        self.caster = Caster::new();
    }

    // ---- shift 指令队列（固定数组） ----

    /// 队列是否空。
    pub fn cmd_empty(&self) -> bool {
        self.cmd_len == 0
    }

    /// 队头指令（若队列非空）。
    pub fn cmd_peek(&self) -> Option<Cmd> {
        if self.cmd_len == 0 {
            None
        } else {
            Some(self.cmd_buf[self.cmd_head])
        }
    }

    /// 队尾入队一条指令（满则忽略）。
    pub fn cmd_push(&mut self, c: Cmd) {
        if self.cmd_len >= MAX_CMDS {
            return;
        }
        let tail = (self.cmd_head + self.cmd_len) % MAX_CMDS;
        self.cmd_buf[tail] = c;
        self.cmd_len += 1;
    }

    /// 弹出队头指令。
    pub fn cmd_pop(&mut self) -> Option<Cmd> {
        let c = self.cmd_peek();
        if c.is_some() {
            self.cmd_head = (self.cmd_head + 1) % MAX_CMDS;
            self.cmd_len -= 1;
        }
        c
    }

    /// 清空队列。
    pub fn cmd_clear(&mut self) {
        self.cmd_head = 0;
        self.cmd_len = 0;
    }

    /// 第 `i` 条待执行指令（0 = 队头）；不存在返回 `None`。表现层绘制 shift 队列标记用。
    pub fn cmd_at(&self, i: usize) -> Option<Cmd> {
        if i >= self.cmd_len {
            None
        } else {
            Some(self.cmd_buf[(self.cmd_head + i) % MAX_CMDS])
        }
    }

    /// C1 疾跑：受击时若在 Boost buff 内，返回**实际应扣到 HP 上的净伤害**（返回一半作为回血，
    /// 并把待结算的移速成长量累进 [`Self::boost_soaked`]）。原版：`hp -= damage; hp += boostvalue`。
    pub fn soak_boost(&mut self, damage: Fix64) -> Fix64 {
        let mut dmg = damage;
        // C1 疾跑：Boost 期间返还一半（净扣一半），返还量累积作移速成长。
        if self.has_buff(BuffKind::Boost) {
            let refund = dmg / Fix64::from_num(2);
            self.boost_soaked += refund;
            dmg -= refund;
        }
        // S007 急行：Haste 期间吸收 50%（上限 s007_absorb），每点吸收 +15 移速（098c Qr）。
        if self.has_buff(BuffKind::Haste) && self.s007_absorb > Fix64::ZERO {
            let absorb = (dmg / Fix64::from_num(2)).min(self.s007_absorb);
            self.s007_absorb -= absorb;
            self.s007_bonus += absorb * Fix64::from_num(15.0);
            dmg -= absorb;
        }
        dmg
    }
}

/// 把 `cur` 朝 `desired` 移动，但单步最多移动 `max_delta` 的矢量变化量。
fn move_toward(cur: Vec2, desired: Vec2, max_delta: Fix64) -> Vec2 {
    let diff = desired - cur;
    let len = diff.length();
    if len <= max_delta {
        desired
    } else {
        cur + diff.normalized() * max_delta
    }
}

/// 把速度 `v` 朝零减速：单步最多减少 `max_delta` 的速率（保留方向）。


#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Fix64, b: f64, tol: f64) -> bool {
        (a.to_num::<f64>() - b).abs() < tol
    }

    #[test]
    fn ice_decay_matches_098c() {
        // 098c 冰面 `ua==3`：`Q←(Q+...)*0.98`（每 0.03s 帧）⇒ 1/60 步长 = `0.98^(5/9)`。
        let want = 0.98_f64.powf(5.0 / 9.0);
        assert!((ICE_DECAY_PER_FRAME - want).abs() < 1e-4, "冰面阻尼应 =0.98^(5/9)≈{want}，实际 {ICE_DECAY_PER_FRAME}");
    }

    #[test]
    fn push_overrides_and_expires() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        p.push(Vec2::new(Fix64::from_num(10.0), Fix64::ZERO), 1.0);
        assert!(p.in_control());
        let dt = Fix64::from_num(0.1);
        for _ in 0..20 {
            p.step_velocity(dt);
            p.tick_buffs(dt);
        }
        // 强制位移 1s：10 单位/秒 × 1s = 10 单位；到期后无自走目标则停。
        assert!(!p.in_control());
        assert!(near(p.pos.x, 10.0, 0.5));
    }

    #[test]
    fn flat_speed_is_additive_and_not_scaled_by_items() {
        // 098c `gR(unit, hR(unit)+X)` 是**平加**移速；`Speed` 变体是倍率，会被鞋子放大 → 用 `FlatSpeed`。
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        let s0 = p.base_speed_for_test().to_num::<f64>();
        p.add_buff(BuffKind::FlatSpeed(60.0), 4.0);
        assert!(near(p.base_speed_for_test(), s0 + 60.0, 1e-3), "平加 +60");
        // 带最高级鞋（Boots3 +40）仍应恰好多 +60（与 `Speed` 倍率式不同）。
        p.set_items(&[crate::item::ItemId::Boots3]);
        assert!(near(p.base_speed_for_test(), s0 + 40.0 + 60.0, 1e-3), "平加不受物品倍率缩放");
    }

    #[test]
    fn buff_stack_refresh_and_expire() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        p.add_buff(BuffKind::Speed(2.0), 1.0);
        p.add_buff(BuffKind::Speed(3.0), 2.0); // 同种刷新为更长
        assert!((p.buff_value(BuffKind::Speed(0.0)) - 3.0).abs() < 1e-6);
        // 等 2s 后到期
        let dt = Fix64::from_num(0.2);
        for _ in 0..10 {
            p.tick_buffs(dt);
        }
        assert!(!p.has_buff(BuffKind::Speed(0.0)));
    }

    /// 098c `jn`（状态时长倍率）：自身增益 ×jn[自己]；敌方减益 ×jn[攻]/jn[受]。
    #[test]
    fn jn_scales_buff_and_debuff_durations() {
        use crate::item::ItemId;
        let mk = || Player::new(0, Vec2::ZERO, Fix64::from_num(100.0));
        let remaining = |p: &Player, k: BuffKind| {
            p.buffs
                .iter()
                .find(|b| b.kind.same_variant(&k))
                .map(|b| b.remaining.to_num::<f64>())
                .unwrap_or(0.0)
        };
        // 自身增益：无怀表 = 原值；怀表 2 → ×1.25。
        let mut a = mk();
        a.add_buff(BuffKind::Reflect, 10.0);
        assert!((remaining(&a, BuffKind::Reflect) - 10.0).abs() < 1e-6, "无怀表应 10");
        let mut b = mk();
        b.set_items(&[ItemId::PocketWatch2]);
        b.add_buff(BuffKind::Reflect, 10.0);
        assert!((remaining(&b, BuffKind::Reflect) - 12.5).abs() < 1e-6, "怀表2 自身增益应 ×1.25");
        // 敌方减益：×jn[攻]/jn[受]。
        let mut vic = mk();
        vic.add_debuff(BuffKind::Tied, 10.0, 1.25); // 攻方怀表
        assert!((remaining(&vic, BuffKind::Tied) - 12.5).abs() < 1e-6, "攻方怀表应延长减益");
        let mut vic2 = mk();
        vic2.set_items(&[ItemId::PocketWatch2]);
        vic2.add_debuff(BuffKind::Tied, 10.0, 1.0); // 受方怀表
        assert!((remaining(&vic2, BuffKind::Tied) - 8.0).abs() < 1e-6, "受方怀表应缩短减益");
    }

    #[test]
    fn stealth_and_tied_buff() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        p.add_buff(BuffKind::Stealth, 1.0);
        assert!(p.stealth());
        p.remove_buff(BuffKind::Stealth);
        assert!(!p.stealth());
        p.add_buff(BuffKind::Tied, 1.0);
        assert!(p.tied());
    }

    #[test]
    fn apply_profile_sync_copies_mastery_forms_items_and_levels() {
        // 回归「第二局 desync」：局间同步必须把精通与形态也从档案灌回世界（此前漏了）。
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        let mut profile = crate::meta::PlayerProfile::new(0, crate::MAX_SKILL_SLOTS);
        profile.skill_levels[0] = 3;
        profile.mastery.life = 2;
        profile.mastery.range = 1;
        profile.mastery.time = 4;
        profile.forms[1] = true;
        profile.items = vec![crate::item::ItemId::Helm1];
        p.apply_profile_sync(&profile);
        assert_eq!(p.skill_levels[0], 3, "技能等级必须同步");
        assert_eq!(p.mastery, [2, 1, 4], "精通必须同步（漏同步会导致第二局 desync）");
        assert!(p.forms[1], "形态必须同步（漏同步会导致第二局 desync）");
        assert_eq!(p.items, vec![crate::item::ItemId::Helm1], "物品必须同步");
    }

    #[test]
    fn charge_grants_stealth_like_windwalk() {
        // 疾风步·冲锋（S010 A 形态）：098c RB 也挂隐身。
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        p.windwalk_state = Fix64::from_num(3.1);
        p.set_windwalk_buffs(200.0);
        assert!(p.stealth());
        let dt = Fix64::from_num(0.1);
        for _ in 0..10 {
            p.tick_buffs(dt);
        }
        // 1.0s 后隐身仍在
        assert!(p.stealth());
    }

    #[test]
    fn pull_adds_to_movement() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        let dt = Fix64::from_num(0.1);
        // 每帧往 pull 方向推（模拟引力场）
        p.pull = Vec2::new(Fix64::ONE, Fix64::ZERO);
        p.step_velocity(dt);
        assert!(near(p.pos.x, 0.1, 1e-3));
    }

    #[test]
    fn self_walk_accelerates_gradually() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        let dt = Fix64::from_num(1.0 / 60.0);
        // war3 尺度：满速 210（BASE_SPEED），起步 = ACCEL*dt ≈ 21.9
        let target = Vec2::new(Fix64::from_num(6000.0), Fix64::ZERO); // 足够远
        p.move_target = Some(target);
        // 第 1 帧：起步速度 = ACCEL * dt（≈21.9），而非瞬时满速 210
        p.step_velocity(dt);
        let first_speed = p.cur_vel.length().to_num::<f64>();
        assert!(
            first_speed > 0.0 && first_speed < BASE_SPEED,
            "起步应渐加速，第一帧速度约 {}, 不应瞬满",
            first_speed
        );
        // 跑几秒应接近满速 BASE_SPEED=210（但略低于，因尚未完全到达满速）
        for _ in 0..120 {
            p.step_velocity(dt);
        }
        let speed = p.cur_vel.length().to_num::<f64>();
        assert!(
            speed > BASE_SPEED * 0.95 && speed <= BASE_SPEED + 0.5,
            "渐加速后应接近满速 {BASE_SPEED}，实际 {}",
            speed
        );
    }

    #[test]
    fn self_walk_decelerates_to_stop() {
        let mut p = Player::new(0, Vec2::ZERO, Fix64::ONE);
        let dt = Fix64::from_num(1.0 / 60.0);
        let target = Vec2::new(Fix64::from_num(3.0), Fix64::ZERO); // 短途
        p.move_target = Some(target);
        let mut prev_speed = 0.0;
        let mut peaked = false;
        let mut stopped_frame = None;
        for frame in 0..120 {
            p.step_velocity(dt);
            let speed = p.cur_vel.length().to_num::<f64>();
            if speed > prev_speed + 1e-6 {
                peaked = true;
            }
            if p.move_target.is_none() && speed < 1e-4 {
                stopped_frame = Some(frame);
                break;
            }
            prev_speed = speed;
        }
        assert!(peaked, "应经历先加速的过程");
        assert!(stopped_frame.is_some(), "到达后应渐减速并在某个时间点完全停住");
        assert!(near(p.pos.x, 3.0, 0.05), "应停在目标点附近");
    }

    // 滑行测试已随 D9 批次2 回退删除：×0.985 摩擦属冰面 -ice/TimeShift 特定状态，
    // 普通地面保持立刹（用户实测确认自然）；冰面系统（Ka/-ice）待做。
}
