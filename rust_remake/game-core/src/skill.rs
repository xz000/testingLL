//! 技能系统 —— 定义与施法状态机。
//!
//! 设计基线（已确认）：
//! - 技能有 **前摇 windup** 与 **后摇 recovery**，均影响结算：前摇期间被打断则施法失败
//! - 等级成长：`实际数值 = 基础值 + 成长系数 × (等级-1)`（可后期调斜率）
//! - 冷却 / 点目标施法；效果由 `World` 在施法完成时执行
//!
//! 初期实现树：C(位移/自保)、R(近战推/闪身)、E(远程)。

use crate::fix::{Fix64, Vec2};

/// 技能树（对应原版按键：C/D/E/F/G/R/T/Y）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SkillTree {
    C,
    R,
    E,
    D,
    Y,
    T,
    F,
    G,
}

impl SkillTree {
    /// 我方技能树数量（索引空间）。
    pub const COUNT: usize = 8;

    /// 树的稳定索引（用于 `Player.silenced_trees` 等数组）。
    pub fn index(self) -> usize {
        match self {
            SkillTree::C => 0,
            SkillTree::R => 1,
            SkillTree::E => 2,
            SkillTree::D => 3,
            SkillTree::Y => 4,
            SkillTree::T => 5,
            SkillTree::F => 6,
            SkillTree::G => 7,
        }
    }

    /// 098c `AC` 沉默的 7 个技能槽对应的树（**不含 F**：098c 7 槽 = S000/D/E/R/T/Y/C）。
    pub fn silenced_by_ac(self) -> bool {
        !matches!(self, SkillTree::F)
    }

    /// 该树是否可在商店**购买/升级**。
    /// 098c：只有 **F 槽不可**（S001/S020/S021 是 Warlock **原生/角色**技能——
    /// `uabi="S128,S000,S001"`、S020=化身/S021=国王由 `fI`/`vI` 替换；`kf` 无对应研究）。
    /// 天罚的强化只经**鲜血之剑**（`Zr`）。
    pub fn is_purchasable(self) -> bool {
        !matches!(self, SkillTree::F)
    }

    /// 技能树的中文名（UI 显示）。
    pub fn name_zh(self) -> &'static str {
        match self {
            SkillTree::C => "身法",
            SkillTree::R => "突击",
            SkillTree::E => "远程",
            SkillTree::D => "弹幕",
            SkillTree::Y => "控场",
            SkillTree::T => "吸血",
            SkillTree::F => "秘法",
            SkillTree::G => "奥术",
        }
    }

    /// 该树下所有可选技能（学习阶段由此挑选）。
    /// **098c 名册**（2026-09-05 定案，D9 技能手感批后）：每槽=098c 原版可选法术，
    /// Unity 版旧技能已从学习列表退役（枚举保留，测试/过渡仍可用，但不可在局内选择）。
    /// G 槽 = 火球固定（098c 人手一把火球，不可选）。
    pub fn skills_in_tree(self) -> &'static [SkillId] {
        use SkillId::*;
        match self {
            SkillTree::G => &[S000],
            // S023 已移除：098c 无此技能（war3map_pretty.j 全库 `S023` 出现 0 次）。
            SkillTree::D => &[S002, S003, S004],
            SkillTree::E => &[S008, S009, S010],
            SkillTree::R => &[S011, S012, S013],
            SkillTree::T => &[S014, S015, S016],
            SkillTree::Y => &[S017, S018, S019],
            SkillTree::C => &[S005, S006, S007],
            // F 槽（2026-09-05 二次考证修正）：普通局 = S001 天罚——098c 施法分派
            // S001→mC（术士单位原生，化身/国王模式才替换）；S020=化身（En4）、S021=国王模式技能。
            // 早前依据 kn[7*i+7]='S021' 判 F=S021 系学习表默认值误读，特此修正。
            SkillTree::F => &[S001],
        }
    }
}

/// 技能键位（原版 8 键，S 为停手）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CastKey {
    C,
    R,
    E,
    D,
    Y,
    T,
    F,
    G,
}

impl CastKey {
    pub const ALL: [CastKey; 8] = [
        CastKey::C,
        CastKey::R,
        CastKey::E,
        CastKey::D,
        CastKey::Y,
        CastKey::T,
        CastKey::F,
        CastKey::G,
    ];

    pub fn as_u32(self) -> u32 {
        match self {
            CastKey::C => 0,
            CastKey::R => 1,
            CastKey::E => 2,
            CastKey::D => 3,
            CastKey::Y => 4,
            CastKey::T => 5,
            CastKey::F => 6,
            CastKey::G => 7,
        }
    }

    pub fn letter(self) -> &'static str {
        match self {
            CastKey::C => "C",
            CastKey::R => "R",
            CastKey::E => "E",
            CastKey::D => "D",
            CastKey::Y => "Y",
            CastKey::T => "T",
            CastKey::F => "F",
            CastKey::G => "G",
        }
    }

    /// 该键对应的技能树。
    pub fn tree(self) -> SkillTree {
        match self {
            CastKey::C => SkillTree::C,
            CastKey::R => SkillTree::R,
            CastKey::E => SkillTree::E,
            CastKey::D => SkillTree::D,
            CastKey::Y => SkillTree::Y,
            CastKey::T => SkillTree::T,
            CastKey::F => SkillTree::F,
            CastKey::G => SkillTree::G,
        }
    }
}

/// 技能标识（覆盖原版全部技能）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SkillId {
    // C：位移/自保
    Boost,
    Shield,
    Shadow,
    Fake,
    // R：近战推 / 闪身
    Blink,
    Blink2,
    DashStrike,
    DashSlash,
    BlinkToWall,
    // E：远程
    Rock,
    StoneShot,
    StealthPush,
    StealthPush2,
    LineBeam,
    LineExplode,
    // D：弹幕
    D2Fireball,
    D3Missile,
    D4Fireball,
    // T：弹幕/吸血
    TLeech,
    T2Shot,
    T2Volley,
    T3Fast,
    T3Fast2,
    TestLeech,
    // Y：线/持续区
    Y1BlueLine,
    Y1BlueLine2,
    Y2Delay,
    Y2Suite,
    Y3Zone,
    Y3Zone2,
    // 测试类
    /// 雷电（D1）：指向性即时射线，命中敌人伤害+推，撞障碍停止。
    TestLightning,
    /// 换位（R3a）：点目标，有敌人则互换位置，否则瞬移过去。
    TestSwap,
    // 预留
    _Reserved,
    _SelfExplode,
    // ===== 098b 名册（PORT_098B_DECISIONS.md M1；编号=war3 技能 ID，数值 port_spec_098b.json） =====
    /// S000 火球（热键 G）：直射弹，命中 KI 伤害+击退并点燃 AoE（xc，2.5s DoT）。
    S000,
    /// S002 闪电（热键 D）：瞬发射线，伤害 6+等级、射程 (1+0.15×oi)×600、KI 击退。
    S002,
    /// S003 追踪弹（热键 D）：锁定点击处最近敌人全速直追，命中 KI 伤害+击退。
    S003,
    /// S004 回旋镖（热键 D）：飞出后回旋拉回施法者，命中 KI + qI 区域二次伤害（M1 先近似回程）。
    S004,
    /// S008 陨石（热键 E）：直飞目标点爆炸 AoE 200，KI($A+2L, .8)；灼烧 nB 数值未解码（TODO M2）。
    S008,
    /// S009 分裂弹（热键 E）：直射弹 KI(3, 1.4)；speed=GB/280 的 GB 未解码（M1 近似 900）。
    S009,
    /// S014 汲取（热键 T）：直射弹双段伤害（JI .2/.6，M1 合并为 .8）；吸血与减速形态 TODO M2。
    S014,
    /// S015 火焰喷射（热键 T）：锥形 5 道火焰小弹，命中 jI(2.6+0.4L, .65) AoE 45。
    S015,
    /// S016 弹跳弹（热键 T）：命中后跳向最近下一个目标，伤害 ×0.8/跳（gc 形态 5+L）。
    S016,
    // ---- M2 批次B：位移/增益系（PORT_098B_DECISIONS.md M2） ----
    /// S005 反射盾（热键 C）：(2.6+0.2L)s 内反弹来袭弹体（098b DC）。
    S005,
    /// S006 时光回溯（热键 C）：3.6s 后闪回施法点并还原 HP（098b fC）。
    S006,
    /// S007 急行（热键 C）：(6.2+0.8L)s +35 移速（098b jR；平地移速 +35 已由 `BuffKind::FlatSpeed` 实现）。
    S007,
    /// S010 疾风步（热键 E）：3.1s 隐身+200 移速（098b OB）。
    /// 破隐一击（098c `bA`）已实现：**需远程精通(xi>0) 才生效**——
    /// 隐身下接触命中在基础伤害外追加一笔 4.6+0.8L，随后解除隐身。
    /// 未点远程精通时只有基础单笔伤害（与技能说明「撞向敌人产生伤害」一致）。
    S010,
    /// S011 瞬间移动（热键 R）：闪现 700+70L（098b hB）。
    S011,
    /// S012 冲撞（热键 R）：1300/s 冲刺 (650+50L)×1.1，命中 KI + 击退冲量。
    /// 注：098b 原案含 0.5s 定身，但 098c 碰撞（CA/BA）实际只做 伤害+魔法吸取+击退+施法者急停，
    /// 不对目标定身；此处对齐 098c，故不施加定身。
    S012,
    /// S013 移形换位（热键 R）：对 900 内目标发射弹体并互换位置（098c MB；已按弹体实现）。
    S013,
    // ---- M2 批次C：场/线控制系 ----
    /// S017 致残（热键 Y）：弹体命中 KI+残废 Tied (4+0.25L)s（098b eC；命中与 AoE 分支已实现）。
    S017,
    /// S018 引力（热键 Y）：飞出引力场吸拉敌人（098b mc 升级版语义；拉速已由 `pull_speed` 实现，落点漩涡差异仍保留）。
    S018,
    /// S019 锁链（热键 Y，098c `uc`/`Uc`）：弹体命中术士/柱子后建立持久链接（弹体随即销毁）。
    /// 链接逻辑全在 `DA` 主循环（**raw** `war3map.j` 4285-4341），不在弹体回调：
    ///   蓝链（Hook，`ga=false`）：术士→ `Q[目标]-=1.4×dir`（拉目标向施法者）；柱子→ `Q[施法者]+=1.4×dir`（自拉）。
    ///   红链（Induction，`ga=true`）：敌人→ `Q[施法者]+=1.4×dir`（自拉）；队友/柱子→ `YI` 沿线红闪电。
    /// 链接期间每 0.18s（`je`）对**敌方**术士造成 `0.2×Yr` 伤害（队友/柱子不掉血）；**无 Tied**。
    /// 柱子锚点不因 `Rr≤89` 断裂；红链命中队友/柱子额外 +100 移速 4s 并 `4.5×jn` 后断链。
    /// 详见 `SKILL_ALIGNMENT_LEDGER.md` §S019。
    S019,
    // ---- M2 批次D：AoE 光环系 ----
    /// S001 天罚（热键 F，普通局唯一 F 技能）：250 AoE 自伤 nova，衰减 1-d/1000，
    /// 伤害 10+血剑数；血剑/面具/守护盾/熔岩靴钩子全挂本技能（098c mC）。
    S001,
    /// S020 灾变（化身模式 En4 专属）：化身者替换 S001，三级递进 AoE（伤害 11/12/13 已映射）。
    S020,
    /// S021 虔诚（国王山丘模式专属）：替换 S001，伤敌 + 队友回血/加速（需队伍系统 TODO）。
    S021,
    // ---- 未实装名册（显式占位；见 warlock098b_def 注释） ----
    /// S022（对象名 Mirror）：098c 中 S011 瞬移的**隐藏禁用 B 形态**（`UnitAddAbility` 后立即
    /// `SetPlayerAbilityAvailable(false)`，见 war3map_pretty.j:25688-25690）；施法分派 `if SC=='S022' then endif`
    /// 为**空分支**（:16574），即 098c 未实装。非独立可选技能、非 098b 推测的「镜像分身」。
    S022,
    /// S023 电弧：**098c 无此技能**（war3map_pretty.j 全库 `S023` 出现 0 次，2026-09-12 审计确认）。
    /// 已从学习树移除并停用（`Unimplemented` 占位），保留 id 仅为映射稳定。
    S023,
    S024,
    S025,
    S026,
    S027,
    S030,
    S031,
    S032,
    S033,
    S034,
    S035,
    S036,
}

impl SkillId {
    /// The F-slot binding stays S001; the active role selects what it casts.
    pub fn with_role_override(self, role_skill: Option<Self>) -> Self {
        if self == Self::S001 {
            role_skill.unwrap_or(self)
        } else {
            self
        }
    }

    /// 每个技能归属的技能树。
    pub fn tree(self) -> SkillTree {
        use SkillId::*;
        match self {
            Boost | Shield | Shadow | Fake => SkillTree::C,
            Blink | Blink2 | DashStrike | DashSlash | TestSwap | BlinkToWall => SkillTree::R,
            Rock | StoneShot | StealthPush | StealthPush2 | LineBeam | LineExplode => SkillTree::E,
            D2Fireball | D3Missile | D4Fireball | TestLightning => SkillTree::D,
            TLeech | T2Shot | T2Volley | T3Fast | T3Fast2 | TestLeech => SkillTree::T,
            Y1BlueLine | Y1BlueLine2 | Y2Delay | Y2Suite | Y3Zone | Y3Zone2 => SkillTree::Y,
            _Reserved | _SelfExplode => SkillTree::G,
            // 098b 热键（mechanics §6.1）：G=火球；D=闪电/追踪弹/回旋镖；E=陨石/分裂弹/疾风步/物品；
            // T=汲取/火焰喷射/弹跳弹/法术2；R=瞬间移动/冲撞/移形换位/法术1；C=反射盾/时光回溯/急行。
            S000 => SkillTree::G,
            S002 | S003 | S004 | S023 => SkillTree::D,
            S008 | S009 | S010 => SkillTree::E,
            S014 | S015 | S016 => SkillTree::T,
            S011 | S012 | S013 => SkillTree::R,
            S005 | S006 | S007 | S022 => SkillTree::C,
            S017 | S018 | S019 => SkillTree::Y,
            S001 | S020 | S021 => SkillTree::F,
            // 未实装名册：归各自热键树（不进 skills_in_tree，学习界面不可选）
            S024 => SkillTree::E,
            S025 => SkillTree::R,
            S026 => SkillTree::T,
            S027 => SkillTree::Y,
            S030 | S032 | S033 | S034 | S035 | S036 => SkillTree::G,
            S031 => SkillTree::Y,
        }
    }

    /// 技能**购买价**（首次学习）。来源：098c `war3map.w3q` 的「购买研究」条目 `gglb`（Gold Cost）实证。
    /// 映射：R002→S000 / R009→S002 / R005→S003 / R00Z→S004 / R00C→S005 / R011→S006 /
    /// R006→S007 / R00A→S008 / R00H→S009 / R00F→S010 / R004→S011 / R007→S012 / R013→S013 /
    /// R00E→S014 / R001→S015 / R003→S016 / R008→S017 / R00G→S018 / R00B→S019（JASS `kf` 分支实证）。
    /// 注：升级价**另有一套**（见 [`Self::upgrade_cost`]）。缺失/测试技能取默认 12。
    pub fn learn_cost(&self) -> i32 {
        use SkillId::*;
        match self {
            S000 => 5,  // 火球（起始技能；此价为 R002 研究）
            S002 => 11, // 闪电
            S003 => 10, // 追踪弹（R005=10，原 11 错）
            S004 => 11, // 回旋镖
            S005 => 13, // 反射盾（R00C=13，原 12 错）
            S006 => 12, // 时光回溯
            S007 => 12, // 急行
            S008 => 14, // 陨石
            S009 => 15, // 分裂弹
            S010 => 15, // 疾风步
            S011 => 11, // 瞬间移动
            S012 => 12, // 冲撞（R007=12，原 11 错）
            S013 => 11, // 移形换位
            S014 => 14, // 汲取
            S015 => 14, // 火焰喷射
            S016 => 14, // 弹跳球
            S017 => 11, // 禁锢
            S018 => 12, // 引力
            S019 => 11, // 锁链
            // S022/S023 已停用（非 098c），保留占位价。
            S022 => 11,
            S023 => 11,
            _ => 12,
        }
    }

    /// **购买**研究的每级增量 = w3q `gglm`（金币 mod/级）= **1**。
    ///
    /// war3 研究价 = `gglb + gglm × 已研究等级`（`glvl` 是**最大等级**不是增量：18 条购买研究
    /// `R009`…`R008` 的 `glvl` 多为 10）。JASS `Jf`（`war3map.j` 12680 / pretty.j 25493）在玩家
    /// 买下第 3/4/5（及第 7 起）个法术时，对**全部购买研究** `AddPlayerTechResearched(+1)`
    /// （`kf` 调用点 `war3map.j` 12867/12898，`oi>2 && oi!=6`）。它升的是**购买**研究，
    /// 使未购法术的购买价每档 **+1 金**（不是 +10）。
    pub const PURCHASE_COST_PER_LEVEL: i32 = 1;

    /// 技能**升级价**（L1→L2 的基价 = 该技能升级研究的 `gglb`；之后每级 + [`Self::upgrade_cost_per_level`]）。
    /// 来源：098c `war3map.w3q` 的「升级研究」条目 `gglb`（JASS `kf` 中 `Kf=='R00P'` 等分支）。
    /// 映射：R002→S000 / R00P→S002 / R00O→S003 / R010→S004 / R00T→S005 / R012→S006 /
    /// R00S→S007 / R00R→S008 / R00U→S009 / R00X→S010 / R00V→S011 / R00W→S012 / R014→S013 /
    /// R00L→S014 / R00J→S015 / R00K→S016 / R00M→S017 / R00N→S018 / R00Q→S019。
    /// 未列者回退 `learn_cost()`（Unity 遗留技能不参与 098c 研究链）。
    pub fn upgrade_cost(&self) -> i32 {
        use SkillId::*;
        match self {
            S000 => 5,
            S002 => 8,
            S003 => 8,
            S004 => 7,
            S005 => 7,
            S006 => 7,
            S007 => 6,
            S008 => 7,
            S009 => 7,
            S010 => 7,
            S011 => 6,
            S012 => 6,
            S013 => 6,
            S014 => 7,
            S015 => 7,
            S016 => 6,
            S017 => 6,
            S018 => 7,
            S019 => 5,
            _ => self.learn_cost(),
        }
    }

    /// 该技能**升级研究**的每级增量 = w3q `gglm` = **1**（所有升级研究一致；`glvl` 是最大等级）。
    pub fn upgrade_cost_per_level(&self) -> i32 {
        1
    }

    pub fn as_u32(self) -> u32 {
        // 密集索引：与 DefTable 一致即可（用于 skill_levels / cooldowns 数组下标）
        use SkillId::*;
        match self {
            Boost => 0,
            Shield => 1,
            Shadow => 2,
            Fake => 3,
            Blink => 4,
            Blink2 => 5,
            DashStrike => 6,
            DashSlash => 7,
            BlinkToWall => 8,
            Rock => 9,
            StoneShot => 10,
            StealthPush => 11,
            StealthPush2 => 12,
            LineBeam => 13,
            LineExplode => 14,
            D2Fireball => 15,
            D3Missile => 16,
            D4Fireball => 17,
            TLeech => 18,
            T2Shot => 19,
            T2Volley => 20,
            T3Fast => 21,
            T3Fast2 => 22,
            TestLeech => 23,
            Y1BlueLine => 24,
            Y1BlueLine2 => 25,
            Y2Delay => 26,
            Y2Suite => 27,
            Y3Zone => 28,
            Y3Zone2 => 29,
            TestLightning => 34,
            TestSwap => 35,
            _Reserved => 32,
            _SelfExplode => 33,
            S000 => 36,
            S003 => 37,
            S004 => 38,
            S002 => 39,
            S008 => 40,
            S009 => 41,
            S014 => 42,
            S015 => 43,
            S016 => 44,
            S005 => 45,
            S006 => 46,
            S007 => 47,
            S010 => 48,
            S011 => 49,
            S012 => 50,
            S013 => 51,
            S017 => 52,
            S018 => 53,
            S019 => 54,
            S001 => 55,
            S020 => 56,
            S021 => 57,
            S022 => 69,
            S023 => 70,
            S024 => 58,
            S025 => 59,
            S026 => 60,
            S027 => 61,
            S030 => 62,
            S031 => 63,
            S032 => 64,
            S033 => 65,
            S034 => 66,
            S035 => 67,
            S036 => 68,
        }
    }

    /// `as_u32` 的逆映射（网络编解码用）。越界返回 `_Reserved`。
    pub fn from_u32(v: u32) -> SkillId {
        use SkillId::*;
        match v {
            0 => Boost,
            1 => Shield,
            2 => Shadow,
            3 => Fake,
            4 => Blink,
            5 => Blink2,
            6 => DashStrike,
            7 => DashSlash,
            8 => BlinkToWall,
            9 => Rock,
            10 => StoneShot,
            11 => StealthPush,
            12 => StealthPush2,
            13 => LineBeam,
            14 => LineExplode,
            15 => D2Fireball,
            16 => D3Missile,
            17 => D4Fireball,
            18 => TLeech,
            19 => T2Shot,
            20 => T2Volley,
            21 => T3Fast,
            22 => T3Fast2,
            23 => TestLeech,
            24 => Y1BlueLine,
            25 => Y1BlueLine2,
            26 => Y2Delay,
            27 => Y2Suite,
            28 => Y3Zone,
            29 => Y3Zone2,
            32 => _Reserved,
            33 => _SelfExplode,
            34 => TestLightning,
            35 => TestSwap,
            36 => S000,
            37 => S003,
            38 => S004,
            39 => S002,
            40 => S008,
            41 => S009,
            42 => S014,
            43 => S015,
            44 => S016,
            45 => S005,
            46 => S006,
            47 => S007,
            48 => S010,
            49 => S011,
            50 => S012,
            51 => S013,
            52 => S017,
            53 => S018,
            54 => S019,
            55 => S001,
            56 => S020,
            57 => S021,
            69 => S022,
            70 => S023,
            58 => S024,
            59 => S025,
            60 => S026,
            61 => S027,
            62 => S030,
            63 => S031,
            64 => S032,
            65 => S033,
            66 => S034,
            67 => S035,
            68 => S036,
            _ => _Reserved,
        }
    }
}

/// 技能效果类型（决定 `World` 施法完成后的处理方式）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SkillEffect {
    /// 疾跑/生命偷取（C1）：一段持续时间内受击返还一半伤害作回血，移速随累积回血成长。
    Boost { duration: Fix64 },
    /// 反弹护盾（C2）：一段时间内自身的护盾泡泡把撞上的弹体/玩家镜向反弹。
    ReflectShield { duration: Fix64 },
    /// 影身定锚（C3）：在当前点放一个标记，再次施法回到标记处（两阶段技能）。
    Shadow,
    /// 幻象（C4）第一阶段：进入「待幻」，等待右键设移动目标时在本体原位留假身并瞬移。
    FakeSetup { max_time: Fix64 },
    /// 闪烁闪身：朝目标方向移动至多 `max_distance` 的单位。
    Blink { max_distance: Fix64 },
    /// 二段闪（R1b）：一次普通闪烁后，进入一个可免冷却再闪一次（更短距离）的窗口。
    /// 直接施放 = 第一次闪；窗口内再施放 = 第二次短闪。
    Blink2 { max_distance: Fix64 },
    /// 冲刺斩（R2b）：进入无限时长 + 全程隐身的直线冲刺，直到玩家给出新的移动命令才解除。
    DashSlash { speed: Fix64 },
    /// 闪到墙（R3b）：沿目标方向射线找最近的障碍/玩家，落在其前；无障碍则闪 `max_distance`。
    BlinkToWall { max_distance: Fix64 },
    /// 高速冲锋：朝目标方向冲锋，期间撞击造成踢击伤害。
    DashStrike {
        speed: Fix64,
        duration: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        push_damage: Fix64,
    },
    /// 远程掷石：在目标位置造一个延时爆炸的 AOE（砸中造成伤害+击退）。
    Rock {
        max_distance: Fix64,
        fuse: Fix64,
        radius: Fix64,
        damage: Fix64,
        bomb_force: Fix64,
    },
    /// 直射弹体：以固定速度沿施法方向飞出，命中（足够近）造成伤害。
    Bullet {
        speed: Fix64,
        damage: Fix64,
        radius: Fix64,
        range: Fix64,
    },
    /// 追踪导弹：朝点击处最近的敌人全速直追（命中爆炸伤+击退）。
    Missile {
        speed: Fix64,
        radius: Fix64,
        damage: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        range: Fix64,
    },
    /// 回旋镖（D2）：持续朝施法者加速回飞 + 撞障碍反弹，命中敌人爆炸伤+击退。
    Boomerang {
        speed: Fix64,
        accelerate: Fix64,
        radius: Fix64,
        damage: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        life: Fix64,
    },
    /// 双香蕉曲线弹（D4）：朝 ±45° 各打一发曲线飞行弹，命中爆炸伤+击退。
    Banana {
        count: u32,
        turn_rad: f64,
        speed: Fix64,
        radius: Fix64,
        damage: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        life: Fix64,
    },
    /// 持续伤害线：短时向前延伸的杀伤段，碰到即伤（原版 E 树线/弹）。
    LineBeam {
        length: Fix64,
        width: Fix64,
        damage: Fix64,
        duration: Fix64,
    },
    /// 吸血链镖（T1b）：命中敌人吸血回己，并自动跳到最近的下一个敌人（链式吸血）。
    ChainLeech {
        speed: Fix64,
        damage: Fix64,
        heal: Fix64,
        range: Fix64,
    },
    /// 跳弹·衰减（T3）：高速镖，命中后跳到最近下一个，伤害逐跳衰减。
    JumpDecay {
        speed: Fix64,
        damage: Fix64,
        range: Fix64,
        ratio_decay: Fix64,
    },
    /// 转镖吸血（TestLeech）：直线飞行一段后折向最近敌人，命中吸血回己。
    TurnLeech {
        speed: Fix64,
        damage: Fix64,
        heal: Fix64,
        turn_delay: Fix64,
        range: Fix64,
    },
    /// 扇面齐射（T2b）：同时喷出若干发扇形爆炸弹。
    Volley {
        bullet_speed: Fix64,
        damage: Fix64,
        count: u32,
        spread_step: f64,
    },
    /// 扇扫连射（T2）：朝目标方向依次喷出若干发爆炸弹（每发角度微转）。
    Sweep {
        bullet_speed: Fix64,
        damage: Fix64,
        count: u32,
        cadence: f64,   // 每发间隔（秒）
        turn_step: f64, // 每发角度步进（弧度）
    },
    /// 跳弹·蓄力（T3b）：命中→爆炸伤+推并原地留一个回返镖；返回施法者即刷新技能冷却，
    /// 且累计的 `damageplus` 让后续伤害更高。
    BonusChain {
        speed: Fix64,
        damage: Fix64,
        range: Fix64,
    },
    /// 回拉线（Y1/Y1b）：命中目标后拉向施法者并持续掉血；`beam`=Y1b 沿路径额外扫射。
    Tether {
        damage: Fix64,
        pull_speed: Fix64,
        duration: Fix64,
        beam: bool,
    },
    /// 撞击迟缓弹（Y2）：直线弹命中后把目标推离一定时长。
    PushShot {
        speed: Fix64,
        damage: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        range: Fix64,
    },
    /// 雷电（D1）：指向性即时射线，命中敌人伤害+推，撞障碍停止（无飞行弹体）。
    Lightning,
    /// 换位（R3a）：点目标，若目标位置附近有敌人则与之互换位置，否则自身瞬移到该点。
    Swap { max_distance: Fix64 },
    /// 束缚线（Y2b）：施法者身后两点反向收拢成线，线上的敌人被束缚（禁施法）。
    BindLine {
        speed: Fix64,
        count: u32,
        bind_time: f64,
    },
    /// 引力场（Y3）：飞行场持续把附近敌人吸向场中心。
    GravityZone {
        speed: Fix64,
        pull_speed: Fix64,
        radius: Fix64,
        life: f64,
        range: Fix64,
    },
    /// 星域持续伤（Y3b）：目标点放一颗星，范围内敌持续掉血、对施法者回血。
    StarZone {
        damage_per_sec: Fix64,
        heal_per_sec: Fix64,
        radius: Fix64,
        duration: f64,
        range: Fix64,
    },
    /// 潜行踢：隐身并在持续时间内对撞击目标造成踢击伤害。
    StealthPush {
        duration: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        push_damage: Fix64,
    },
    /// 潜行踢·连推（E2b）：同 E2，但撞到障碍后 0.3s 重新触发一次踢击（窗口内可反复）。
    StealthPush2 {
        duration: Fix64,
        push_power: Fix64,
        push_time: Fix64,
        push_damage: Fix64,
    },
    /// 滚动火球（E1b）：沿定速直线滚动，接触范围内敌人持续掉血。
    RollProjectile {
        speed: Fix64,
        damage_per_sec: Fix64,
        radius: Fix64,
        range: Fix64,
    },
    /// 撒弹线·E3：沿方向飞行的线，到终点一次性撒扇形弹。
    ScatterBurst {
        speed: Fix64,
        range: Fix64,
        count: u32,
        step_rad: f64,
        bullet_speed: Fix64,
    },
    /// 撒弹线·E3b：飞行途中每 `interval` 秒撒一发并旋转方向。
    ScatterPeriodic {
        speed: Fix64,
        range: Fix64,
        count: u32,
        interval: f64,
        bullet_speed: Fix64,
        turn_rad: f64,
    },
    /// 尚未实现/占位：契约上存在但暂不落地效果（绑定后施法会被消耗，但不产生作用）。
    Unimplemented,
    /// 镜像分身（文档 C 栏）：生成 `count` 个跟随施法者、模仿移动并周期施放火球的分身；
    /// 施法者获得 `speed_bonus` 移速倍率、持续 `duration`，期间免疫锁链与减益。
    /// 分身火球伤害走 growth.damage（文档 1/1.5/2/2.5/3/3.5）。
    Mirror {
        count: u32,
        duration: Fix64,
        speed_bonus: Fix64,
        fire_interval: Fix64,
        clone_offset: Fix64,
    },
    /// 098b 名册投射物（PORT_098B_DECISIONS.md M1/M2；数值来自 `port_098b/data/port_spec_098b.json`，
    /// 已是 war3 尺度——**直通 DefTable::def，不经 legacy_scale_def 缩放**）。
    ///
    /// 伤害/击退在命中时按 KI/FI 公式结算（`world::warlock_ki_impact`）：
    /// - 伤害（FI）= `gX × Gn[攻] × hn[守]`；gX = growth.damage_base/damage_delta 随等级。
    /// - 击退初速（KI）= `(100+目标魔法) × gX × kb_ji`（动态，见 world::warlock_ki_knockback，D9）。
    Warlock098b {
        /// 运动学形态（直线/追踪/回旋/弹跳）。
        proj: W098bProjKind,
        /// 弹速（war3 单位/秒，spec.projectile.speed）。
        speed: Fix64,
        /// 命中半径（spec.projectile.radius）。
        radius: Fix64,
        /// 存活秒数（spec.projectile.life 已按 oi=0 求值）。
        life: Fix64,
        /// 击退系数 JI（KI 公式的末项，如火球 `1.1*eb` → eb=1 时 1.1）。
        kb_ji: Fix64,
        /// 命中点燃：DoT 总伤害（在 IGNITE_SEC 内均摊；098b 火球 xc 点燃）。
        ignite: Option<Fix64>,
        /// 命中/寿命尽时的 AoE 爆炸半径（陨石 200；None=单体命中）。
        blast: Option<Fix64>,
        /// 连发数（火焰喷射锥形 5 道；其余 1）。
        count: u32,
        /// 连发角度步进（弧度，喷火 5.5°≈0.096；count=1 时忽略）。
        spread_step: f64,
        /// 命中副作用（默认 Ki；S017 残废 / S019 拉拽）。
        on_hit: W098bOnHit,
    },
    /// 098b 即时射线（S002 闪电）：无弹体，沿施法方向找首个命中（玩家或障碍截断），
    /// KI 伤害+击退并写 `lightning_visual` 供 client 画闪电线。
    /// FI 伤害 gX = growth.damage（随等级，闪电 6+1×L）。
    W098bBolt {
        /// 射程（闪电 (1+0.15×oi)×600 → oi=0 为 600）。
        range: Fix64,
        /// KI 击退系数 JI。
        kb_ji: Fix64,
    },
    /// 098b 以自身为中心的 AoE nova（M2 批次D：S001/S020/S021）：复用 explode_at
    /// （中心伤害 + 线性距离衰减 + 连线击退）。伤害 gX 走 growth.damage（随等级）。
    W098bNova {
        kind: W098bNovaKind,
        /// AoE 半径（S020 按玩家 stage 取 300/300/400，此处填基础值）。
        radius: Fix64,
        /// KI 击退系数 JI。
        kb_ji: Fix64,
    },
    /// 098b 位移/增益系（M2 批次B：S005/S006/S007/S010/S011/S012/S013）。
    /// 数值口径：duration/damage/max_distance 全走 growth（stats 按施法等级求值）；
    /// `speed` 为不随等级的常量（Dash 冲刺速度 / Haste·Windwalk 的移速乘数，war3 加法移速按
    /// 基础 210 换算成乘数，如 +35 → 1+35/210）。
    W098bUtility {
        kind: W098bUtilKind,
        speed: Fix64,
        /// Blink/Swap/Dash 的最大距离 L1 基准（成长走 growth.max_distance）。
        max_distance: Fix64,
    },
}

/// 098b AoE nova 子类型。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum W098bNovaKind {
    /// S001 天罚：固定 250 半径，KI($A) 伤害。
    Smiting,
    /// S020 灾变：三级递进（玩家 catastrophe_stage 0→1→2 循环），半径 300/300/400、伤害递增。
    Catastrophe,
    /// S021 虔诚：敌 250 伤 + 自奶 gX×0.5（友方队伍奶 TODO，无队伍时只奶自己）。
    Devotion,
}

/// 098b 位移/增益子类型。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum W098bUtilKind {
    /// S005 反射盾：反弹来袭弹体（duration = 2.6+0.2L）。
    Reflect,
    /// S006 时光回溯：3.6s 后闪回施法点并还原 HP。
    Rewind,
    /// S007 急行：+35 移速（duration = 6.2+0.8L）；已由平地移速 buff 实现。
    Haste,
    /// S010 疾风步：隐身 +200 移速（duration 3.1）；破隐一击见碰撞结算（098c bA）。
    Windwalk,
    /// S011 闪现：瞬移至多 700+70L。
    Blink,
    /// S010 疾风步·冲锋（形态 A，098c RB）：移速 buff + 接触踢击伤害（kick 窗口=持续时长）。
    Charge,
    /// S012 冲撞·凤凰（形态 B，098c WB）：可操向冲刺——移动指令转向并发射凤凰弹。
    Phoenix,
    /// S012 冲撞：1300/s 冲刺至多 (650+50L)×1.1，命中 KI+击退（对齐 098c：无定身）。
    Dash,
    /// S013 移形换位：对 900 内目标发射弹体，命中后互换位置（098c MB）。
    Swap,
}

/// 098b 投射物运动学形态。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum W098bProjKind {
    /// 直线飞行（S000 火球/S008 陨石/S009 分裂弹/S014 汲取等）。
    Straight,
    /// 锁定目标全速直追（S003 追踪弹：速度含施法者动量，M1 忽略动量项）。
    Homing,
    /// 回旋镖（S004）：飞出后半程拉回施法者（098b 为侧向分量公式，M1 以出-回近似，TODO M2 对齐）。
    Boomerang,
    /// 弹跳弹（S016）：命中后跳向最近下一个目标（跳过上一目标），伤害 ×0.8/跳。
    Bounce,
    /// 岩浆滚石（S008 形态 B，098c OB）：慢速巨石滚动，持续推撞+「肉饼」减速、
    /// 吸收敌方弹体，到点/寿命尽爆炸（B4 形态切换批）。
    Magma,
}

/// 098b 弹体命中副作用（附加在 KI 伤害+击退之上的控制效果；时长走 growth.duration）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum W098bOnHit {
    /// 默认：仅 KI 伤害+击退。
    Ki,
    /// S012B 凤凰弹：命中者在限时内每次施法都额外增加张力。
    Phoenix,
    /// S017 致残：命中附加 Tied（残废禁施法/禁移动近似）(4+0.25L)s。
    Cripple,
    /// S019 锁链·钩引（蓝链）：命中术士 → 持续把目标拉向施法者；命中柱子 → 把施法者拉向柱子。
    /// 拉拽/伤害在 098c `DA` 主循环（**raw** `war3map.j` 4312 / 4321），非弹体回调；**无 Tied**、
    /// 对队友不掉血（伤害仅 `cn!=cn`）。
    /// ⚠ 撞柱分支未实现（当前撞柱走 `world.rs:2249` 兜底销毁）；命中判定也应为「含队友」
    /// （098c 碰撞 `Nv`，raw 4389）。见 `SKILL_ALIGNMENT_LEDGER.md` §S019。
    ChainPull,
    /// S008 陨石灼烧「烤肉饼」（098b nB，D7）：命中附加 Scorched debuff（输出 ×0.1 + 禁疗 4s）；
    /// 持续伤害来自命中处的灼烧场（ignite/Star），时长走 growth.duration（4s）。
    Scorched,
    /// S014 汲取·减速（形态 A，098c `vc`）：
    /// 命中**敌人** → 移速 **−`Kr`(=70)**（`hR/gR` 是移速；`(3+L)×jn` 秒后 `YB` 归还）+ 真伤 `5+L`
    ///              + **回血球**（飞回施法者，64 内治疗 `(5+L)×Gn×hn×(1+.08vi)`）；
    /// 命中**友军** → 移速 **+70** + 治疗 `5+L`。
    DrainSlow,
    /// S014 汲取·削弱（形态 B，098c `oc`）：
    /// 命中**敌人** → `Gn ×0.5`（时长 `(6+1.5L)×jn[攻]/jn[受]`）+ 真伤 `4+L` + 回血球；
    /// 命中**友军** → `Gn ×1.1` + **转向最近的敌方对象**（600/s 瞬转）继续飞。
    Weaken,
    /// S014 回血球（098c `ZB`，`vc`/`oc` 命中后生成）：飞向施法者，**距 64 内**治疗 `gx` 并销毁。
    DrainOrb,
    /// S016 弹跳弹·充能（形态 B，098c `dc`）：命中**任意术士**后生成一枚「魂」（`dc` spawn）。
    /// 真正的冷却刷新在魂飞回施法者时（见 `SoulReturn`），不是命中瞬间。
    Recharge,
    /// S016B 回飞的魂（098c `cc` 13633）：飞向施法者，**距 64 内**才清 `S016` 冷却（`Nc`）并销毁。
    SoulReturn,
    /// S019 锁链·红链/诱导（形态 B）：命中**敌人** → 把施法者拉向敌人（**raw** `DA` 4298），**无 YI**；
    /// 命中**队友/柱子** → `YI` 沿线切割敌人（raw `DA` 4305 / 4318）+ `sc`(raw 14195) 的 +100 移速 4s、
    /// `S031→2`、`4.5×jn` 后断链。
    /// ⚠ 我方现状：队友分支只做一次性闪电、漏掉 +100 移速/断链/持续 YI；柱子分支完全缺失；
    /// 且敌人分支错误地开了 `beam`。见 `SKILL_ALIGNMENT_LEDGER.md` §S019。
    RedChain,
    /// S017 禁锢·沉默（形态 B，098c CC）：禁施法（可移动）。
    /// （旧：直接命中施加；现已改由 `TwinSilence` 线段处理。）
    Silence,
    /// **S017B 双生弹**（098c `CC`/`cC`/`BC`）：两枚孪生弹只与弹体碰（`Av[+2]`）；
    /// 任一到期时在两弹间连一条闪电，沿线段（垂距 <100、落在线段内）对异队施加沉默（`AC`）。
    TwinSilence,
    /// S013A 移形换位（098c `MB`）：弹体命中敌人 → 施法者与目标**互换位置**，弹体销毁。
    SwapTarget,
    /// S013B 搬运（098c `pB`）：弹体到达后把**施法者传送到弹体位置**（命中/到期均可用）。
    CarrySelf,
    /// S018B 力场弹（098c `Mc`）：850/s 飞行弹，**不参与碰撞**（`Av` 全 false），到点生成力场（`Gv=ca`）。
    /// 力场参数复用弹体字段：`radius`=力场半径、`gx`=DPS、`ignite`=每秒治疗、`debuff_dur`=持续。
    StarField,
}

/// 由等级推导的完整数值（成长采用"基础 + 每级斜率"的简单线性模型）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SkillStats {
    pub windup: Fix64,
    pub recovery: Fix64,
    pub cooldown: Fix64,
    // 效果参数（未用到时为 0）
    pub damage: Fix64,
    pub range: Fix64,
    pub radius: Fix64,
    pub duration: Fix64,
    pub speed: Fix64,
    pub push_power: Fix64,
    pub push_time: Fix64,
    pub push_damage: Fix64,
    pub max_distance: Fix64,
    /// 附加值：护盾强度 / 弹体宽度 等（未用到时为 0）
    pub extra: Fix64,
}

/// 一个技能在其`等级 l`下的成长参数：基础值 + 斜率×(l-1)。
#[derive(Copy, Clone, Debug)]
pub struct SkillGrowth {
    pub windup_base: f64,
    pub windup_delta: f64,
    pub recovery_base: f64,
    pub cooldown_base: f64,
    pub cooldown_delta: f64, // 冷却通常随等级降低（负数）
    pub damage_base: f64,
    pub damage_delta: f64,
    pub range_base: f64,
    pub radius_base: f64,
    pub radius_delta: f64,
    pub duration_base: f64,
    pub duration_delta: f64,
    /// 若提供，则逐级覆盖 duration（真实逐级值，真值源：098c w3a tooltip）。
    pub duration_levels: Option<&'static [f64]>,
    pub speed_base: f64,
    pub push_power_base: f64,
    pub push_power_delta: f64,
    pub push_time_base: f64,
    pub push_damage_base: f64,
    pub push_damage_delta: f64,
    pub max_distance_base: f64,
    pub max_distance_delta: f64,
    /// 护盾吸收量/弹体宽度等附加值（用于 Shield / Bullet / LineBeam 的 width、shield 强度）。
    pub extra_base: f64,
    pub extra_delta: f64,
    // mana_cost 已随无蓝量系统移除（PORT_098B_DECISIONS.md D3）。
    /// 逐档冷却覆盖（可选）：索引 = level-1（L1 起）。存在则忽略 base+delta（098c 逐档非线性）。
    pub cooldown_levels: Option<&'static [f64]>,
    /// 逐档伤害覆盖（可选）：索引 = level-1。
    pub damage_levels: Option<&'static [f64]>,
}

impl SkillGrowth {
    pub fn stats(&self, level: u32) -> SkillStats {
        let l = (level.max(1) as f64) - 1.0;
        SkillStats {
            windup: Fix64::from_num(self.windup_base + self.windup_delta * l),
            recovery: Fix64::from_num(self.recovery_base),
            cooldown: Fix64::from_num(
                self.cooldown_levels
                    .and_then(|a| a.get(level.max(1) as usize - 1).copied())
                    .unwrap_or(self.cooldown_base + self.cooldown_delta * l)
                    .max(0.1),
            ),
            damage: Fix64::from_num(
                self.damage_levels
                    .and_then(|a| a.get(level.max(1) as usize - 1).copied())
                    .unwrap_or(self.damage_base + self.damage_delta * l),
            ),
            range: Fix64::from_num(self.range_base),
            radius: Fix64::from_num(self.radius_base + self.radius_delta * l),
            duration: Fix64::from_num(
                self.duration_levels
                    .and_then(|a| a.get(level.max(1) as usize - 1).copied())
                    .unwrap_or(self.duration_base + self.duration_delta * l),
            ),
            speed: Fix64::from_num(self.speed_base),
            push_power: Fix64::from_num(self.push_power_base + self.push_power_delta * l),
            push_time: Fix64::from_num(self.push_time_base),
            push_damage: Fix64::from_num(self.push_damage_base + self.push_damage_delta * l),
            max_distance: Fix64::from_num(self.max_distance_base + self.max_distance_delta * l),
            extra: Fix64::from_num(self.extra_base + self.extra_delta * l),
        }
    }
}

/// 技能定义（静态信息 + 成长规则）。
#[derive(Copy, Clone, Debug)]
pub struct SkillDef {
    pub id: SkillId,
    pub tree: SkillTree,
    pub name: &'static str,
    /// 是否需要点目标（`true` → 用点击方向/落点；`false` → 无需目标）
    pub needs_point: bool,
    /// 施法完成后的效果类型
    pub effect: SkillEffect,
    pub growth: SkillGrowth,
}

impl SkillDef {
    /// 是否仍可施放（不处于施法/后摇、且满足冷却）——由 CastEvent 状态判断。
    pub fn stats_at(&self, level: u32) -> SkillStats {
        self.growth.stats(level)
    }
    // mana_cost() 已随无蓝量系统移除（PORT_098B_DECISIONS.md D3）。
}

/// 施法请求被拒绝的原因。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CastError {
    /// 仍在施法（前摇）或后摇中
    Busy,
    /// 冷却中
    CoolingDown { remaining: Fix64 },
    /// 距离过近 / 目标无效（点目标类技能）
    InvalidTarget,
}

/// 一次施法状态机的当前阶段。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CastPhase {
    Idle,
    /// 前摇中（施法准备，被打断则失败）
    Windup {
        id: SkillId,
        target: Option<Vec2>,
        remaining: Fix64,
    },
    /// 后摇中（施法已生效，等待收招）
    Recovery { id: SkillId, remaining: Fix64 },
}

/// 施法者状态：前/后摇 + 冷却。
///
/// 冷却用一个小固定数组表示（`SkillId::_Reserved` 为占位），
/// 全部使用定点数递增/递减，保证确定性。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Caster {
    phase: CastPhase,
    cooldowns: [Fix64; MAX_SKILL_SLOTS],
}

const MAX_SKILL_SLOTS: usize = crate::MAX_SKILL_SLOTS;

impl Caster {
    pub fn new() -> Self {
        Caster {
            phase: CastPhase::Idle,
            cooldowns: [Fix64::ZERO; MAX_SKILL_SLOTS],
        }
    }
}

impl Default for Caster {
    fn default() -> Self {
        Self::new()
    }
}

impl Caster {

    pub fn phase(&self) -> CastPhase {
        self.phase
    }

    /// 该技能的剩余冷却（0 表示可用）。
    pub fn cooldown_remaining(&self, id: SkillId) -> Fix64 {
        self.cooldowns[id.as_u32() as usize]
    }

    /// 清零某个技能的冷却（供 T3b 回返镖到位刷新冷却等使用）。
    pub fn reset_cooldown(&mut self, id: SkillId) {
        self.cooldowns[id.as_u32() as usize] = Fix64::ZERO;
    }

    /// （序列化用）原始读取 phase + 冷却数组。
    pub(crate) fn raw_snapshot(&self) -> (CastPhase, [Fix64; MAX_SKILL_SLOTS]) {
        (self.phase, self.cooldowns)
    }
    /// （序列化用）原始恢复 phase + 冷却数组。
    pub(crate) fn raw_restore(&mut self, phase: CastPhase, cooldowns: [Fix64; MAX_SKILL_SLOTS]) {
        self.phase = phase;
        self.cooldowns = cooldowns;
    }

    /// 是否正处于施法或后摇中。
    pub fn is_busy(&self) -> bool {
        !matches!(self.phase, CastPhase::Idle)
    }

    /// 是否正处于前摇（施法准备）中。前摇期间不能移动。
    pub fn is_windup(&self) -> bool {
        matches!(self.phase, CastPhase::Windup { .. })
    }

    /// A different cast can replace windup. Repeated input for the same cast
    /// must leave its timer running.
    pub fn can_start_cast(&self, skill: SkillId) -> bool {
        match self.phase {
            CastPhase::Idle => true,
            CastPhase::Windup { id, .. } => id != skill,
            CastPhase::Recovery { .. } => false,
        }
    }

    /// 尝试开始施法。校验冷却、前/后摇与目标有效性。
    pub fn try_cast(
        &mut self,
        def: &SkillDef,
        level: u32,
        target: Option<Vec2>,
        self_pos: Vec2,
        self_radius: Fix64,
    ) -> Result<(), CastError> {
        if !self.can_start_cast(def.id) {
            return Err(CastError::Busy);
        }
        let cd = self.cooldowns[def.id.as_u32() as usize];
        if cd > Fix64::ZERO {
            return Err(CastError::CoolingDown { remaining: cd });
        }
        // 点目标技能：目标过近时把落点钳制到最小施法距离，而不是拒绝施法。
        // （原版直接判失败会导致“点了没反应”，且随位置偶发——改为钳制更友好、行为确定。）
        let mut target = target;
        if def.needs_point {
            match target {
                None => return Err(CastError::InvalidTarget),
                Some(t) => {
                    let min_range = self_radius.min(Fix64::from_num(1.0))
                        + Fix64::from_num(0.5);
                    let d = t - self_pos;
                    let len = d.length();
                    if len < min_range && len > Fix64::ZERO {
                        // 朝点击方向，但至少飞到最小施法距离
                        target = Some(self_pos + d.normalized() * min_range);
                    }
                }
            }
        }
        let stats = def.stats_at(level);
        let windup = stats.windup;
        self.phase = CastPhase::Windup {
            id: def.id,
            target,
            remaining: windup,
        };
        Ok(())
    }

    /// 被打断（被踢飞 / 重大控制）。非 Idle 时施法失败并退回 Idle。
    pub fn interrupt(&mut self) {
        if !matches!(self.phase, CastPhase::Idle) {
            self.phase = CastPhase::Idle;
        }
    }

    /// 一帧推进：前摇计时 → 施法完成，后摇计时 → 冷却计时。
    ///
    /// 返回 `Ok(Some((id, target)))` 表示此帧内前摇结束、需要执行效果；
    /// 返回 `Err(())` 表示施法完成但效果执行由调用方处理。
    pub fn advance(&mut self, dt: Fix64) -> Option<(SkillId, Option<Vec2>)> {
        // 冷却计时
        for cd in self.cooldowns.iter_mut() {
            if *cd > Fix64::ZERO {
                *cd = (*cd - dt).max(Fix64::ZERO);
            }
        }
        match self.phase {
            CastPhase::Idle => None,
            CastPhase::Windup { id, target, remaining } => {
                if remaining <= dt {
                    // 前摇结束 → 命中结算；进入后摇
                    let rec = self_recovery(id);
                    self.phase = CastPhase::Recovery { id, remaining: rec };
                    Some((id, target))
                } else {
                    self.phase = CastPhase::Windup {
                        id,
                        target,
                        remaining: remaining - dt,
                    };
                    None
                }
            }
            CastPhase::Recovery { id, remaining } => {
                if remaining <= dt {
                    self.phase = CastPhase::Idle;
                } else {
                    self.phase = CastPhase::Recovery {
                        id,
                        remaining: remaining - dt,
                    };
                }
                None
            }
        }
    }

    /// 施法完成/开始后设置冷却（由效果执行方调用）。
    pub fn begin_cooldown(&mut self, id: SkillId, level: u32, alt: bool) {
        let def = DefTable::def_for(id, alt);
        self.cooldowns[id.as_u32() as usize] = def.stats_at(level).cooldown;
    }
}

fn self_recovery(_id: SkillId) -> Fix64 {
    // 后摇统一取技能定义中的 recovery；这里由 DefTable 提供
    DefTable::def(_id).stats_at(1).recovery
}

// ===== 098b 尺度过渡缩放（PORT_098B_DECISIONS.md D4） =====
//
// 旧（Unity demo 微缩）数值 → war3 尺度的三类因子。世界尺度已切到 war3（balance.rs），
// 但技能表条目仍是旧尺度字面量——过渡期在 `DefTable::def()` 出口单点放大，
// **098b 名册替换完成时整体删除**（届时数值直接来自 port_spec_098b.json，无需换算）。
//
// 类别口径：速度类（speed/击退力/拉拽/加速度）×65.625（=210/3.2）；距离类（range/max_distance/length）×60（=1200/20）；
// 半径类（radius/width）×16（=16/1）。时长（秒）与伤害**不缩放**（HP 尺度 100 不变）。
const LEGACY_SPEED: f64 = 65.625;
const LEGACY_DIST: f64 = 60.0;
const LEGACY_RADIUS: f64 = 16.0;

fn sc(x: Fix64, factor: f64) -> Fix64 {
    Fix64::from_num(x.to_num::<f64>() * factor)
}

/// 对旧尺度技能定义做三类因子缩放（字段级，含 growth 成长参数）。
fn legacy_scale_def(mut d: SkillDef) -> SkillDef {
    use SkillEffect::*;
    let e = d.effect;
    d.effect = match e {
        Boost { duration } => Boost { duration },
        ReflectShield { duration } => ReflectShield { duration },
        Shadow => Shadow,
        FakeSetup { max_time } => FakeSetup { max_time },
        Blink { max_distance } => Blink { max_distance: sc(max_distance, LEGACY_DIST) },
        Blink2 { max_distance } => Blink2 { max_distance: sc(max_distance, LEGACY_DIST) },
        BlinkToWall { max_distance } => BlinkToWall { max_distance: sc(max_distance, LEGACY_DIST) },
        DashSlash { speed } => DashSlash { speed: sc(speed, LEGACY_SPEED) },
        DashStrike { speed, duration, push_power, push_time, push_damage } => DashStrike {
            speed: sc(speed, LEGACY_SPEED),
            duration,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            push_damage,
        },
        Rock { max_distance, fuse, radius, damage, bomb_force } => Rock {
            max_distance: sc(max_distance, LEGACY_DIST),
            fuse,
            radius: sc(radius, LEGACY_RADIUS),
            damage,
            bomb_force: sc(bomb_force, LEGACY_SPEED),
        },
        Bullet { speed, damage, radius, range } => Bullet {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            radius: sc(radius, LEGACY_RADIUS),
            range: sc(range, LEGACY_DIST),
        },
        Missile { speed, radius, damage, push_power, push_time, range } => Missile {
            speed: sc(speed, LEGACY_SPEED),
            radius: sc(radius, LEGACY_RADIUS),
            damage,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            range: sc(range, LEGACY_DIST),
        },
        Boomerang { speed, accelerate, radius, damage, push_power, push_time, life } => Boomerang {
            speed: sc(speed, LEGACY_SPEED),
            accelerate: sc(accelerate, LEGACY_SPEED),
            radius: sc(radius, LEGACY_RADIUS),
            damage,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            life,
        },
        Banana { count, turn_rad, speed, radius, damage, push_power, push_time, life } => Banana {
            count,
            turn_rad,
            speed: sc(speed, LEGACY_SPEED),
            radius: sc(radius, LEGACY_RADIUS),
            damage,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            life,
        },
        LineBeam { length, width, damage, duration } => LineBeam {
            length: sc(length, LEGACY_DIST),
            width: sc(width, LEGACY_RADIUS),
            damage,
            duration,
        },
        ChainLeech { speed, damage, heal, range } => ChainLeech {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            heal,
            range: sc(range, LEGACY_DIST),
        },
        JumpDecay { speed, damage, range, ratio_decay } => JumpDecay {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            range: sc(range, LEGACY_DIST),
            ratio_decay,
        },
        TurnLeech { speed, damage, heal, turn_delay, range } => TurnLeech {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            heal,
            turn_delay,
            range: sc(range, LEGACY_DIST),
        },
        Volley { bullet_speed, damage, count, spread_step } => Volley {
            bullet_speed: sc(bullet_speed, LEGACY_SPEED),
            damage,
            count,
            spread_step,
        },
        Sweep { bullet_speed, damage, count, cadence, turn_step } => Sweep {
            bullet_speed: sc(bullet_speed, LEGACY_SPEED),
            damage,
            count,
            cadence,
            turn_step,
        },
        BonusChain { speed, damage, range } => BonusChain {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            range: sc(range, LEGACY_DIST),
        },
        Tether { damage, pull_speed, duration, beam } => Tether {
            damage,
            pull_speed: sc(pull_speed, LEGACY_SPEED),
            duration,
            beam,
        },
        PushShot { speed, damage, push_power, push_time, range } => PushShot {
            speed: sc(speed, LEGACY_SPEED),
            damage,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            range: sc(range, LEGACY_DIST),
        },
        Lightning => Lightning,
        Swap { max_distance } => Swap { max_distance: sc(max_distance, LEGACY_DIST) },
        BindLine { speed, count, bind_time } => BindLine {
            speed: sc(speed, LEGACY_SPEED),
            count,
            bind_time,
        },
        GravityZone { speed, pull_speed, radius, life, range } => GravityZone {
            speed: sc(speed, LEGACY_SPEED),
            pull_speed: sc(pull_speed, LEGACY_SPEED),
            radius: sc(radius, LEGACY_RADIUS),
            life,
            range: sc(range, LEGACY_DIST),
        },
        StarZone { damage_per_sec, heal_per_sec, radius, duration, range } => StarZone {
            damage_per_sec,
            heal_per_sec,
            radius: sc(radius, LEGACY_RADIUS),
            duration,
            range: sc(range, LEGACY_DIST),
        },
        StealthPush { duration, push_power, push_time, push_damage } => StealthPush {
            duration,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            push_damage,
        },
        StealthPush2 { duration, push_power, push_time, push_damage } => StealthPush2 {
            duration,
            push_power: sc(push_power, LEGACY_SPEED),
            push_time,
            push_damage,
        },
        RollProjectile { speed, damage_per_sec, radius, range } => RollProjectile {
            speed: sc(speed, LEGACY_SPEED),
            damage_per_sec,
            radius: sc(radius, LEGACY_RADIUS),
            range: sc(range, LEGACY_DIST),
        },
        ScatterBurst { speed, range, count, step_rad, bullet_speed } => ScatterBurst {
            speed: sc(speed, LEGACY_SPEED),
            range: sc(range, LEGACY_DIST),
            count,
            step_rad,
            bullet_speed: sc(bullet_speed, LEGACY_SPEED),
        },
        ScatterPeriodic { speed, range, count, interval, bullet_speed, turn_rad } => ScatterPeriodic {
            speed: sc(speed, LEGACY_SPEED),
            range: sc(range, LEGACY_DIST),
            count,
            interval,
            bullet_speed: sc(bullet_speed, LEGACY_SPEED),
            turn_rad,
        },
        // 镜像分身：分身偏移/火球间隔为长度/时长类（不缩放），其余字段为计数/倍率/时长（不缩放）。
        Mirror { count, duration, speed_bonus, fire_interval, clone_offset } => Mirror {
            count,
            duration,
            speed_bonus,
            fire_interval,
            clone_offset,
        },
        Unimplemented => Unimplemented,
        // 098b 名册已是 war3 尺度，透传不缩放（PORT_098B_DECISIONS.md D4）。
        w @ Warlock098b { .. } => w,
        b @ W098bBolt { .. } => b,
        u @ W098bUtility { .. } => u,
        n @ W098bNova { .. } => n,
    };
    // growth：速度/击退力/距离/半径类基础与斜率同比放大；时长/伤害/冷却不动。
    let g = &mut d.growth;
    g.speed_base *= LEGACY_SPEED;
    g.push_power_base *= LEGACY_SPEED;
    g.push_power_delta *= LEGACY_SPEED;
    g.range_base *= LEGACY_DIST;
    g.max_distance_base *= LEGACY_DIST;
    g.max_distance_delta *= LEGACY_DIST;
    g.radius_base *= LEGACY_RADIUS;
    g.radius_delta *= LEGACY_RADIUS;
    d
}

/// 技能定义表（初期实现：C / R / E 三棵树）。
///
/// 数值参考原版（R1/R2/R3b/E1/E2/C1/C3/C4）；前摇/后摇为本重写新增的
/// 网络手感补偿设计，先在原地取保守值，后续再调斜率。
/// 点目标技能的“最大施法距离”（权威模拟与客户端指示线共用）。
/// `None` = 不限（098c `aran=99999` 的跟随鼠标类技能）。
/// - S008 陨石：098c `aran=1200`；
/// - S009/S014：JASS 按 `700*(1+.1*时间精通)` 截断；
/// - 其余：优先 `growth.max_distance`（Blink/Dash/Swap/Bounce），否则按投射物 `speed*life` / Bolt `range`。
pub fn cast_max_distance(
    id: SkillId,
    alt: bool,
    level: u32,
    time_mastery: u32,
) -> Option<Fix64> {
    let def = if alt {
        DefTable::def_alt(id).unwrap_or_else(|| DefTable::def(id))
    } else {
        DefTable::def(id)
    };
    let stats = def.stats_at(level);
    // 098c S012B（凤凰）没有施法距离；点地只决定转向方向。
    if id == SkillId::S012 && alt {
        return None;
    }
    let time_scale = 1.0 + 0.1 * time_mastery as f64;
    // 098c：S003/S004 投射物寿命/航程 +15%/级（`1+1.5*.1*ei`），其余 W098b +10%；S002 闪电也 +15%。
    let heavy_scale = 1.0 + 0.15 * time_mastery as f64;
    if stats.max_distance > Fix64::ZERO {
        let scale = match id {
            // 098c: S012 `NB=(650+50Wr)*(1+.1ei)`；S013 900/600*(1+.1ei)；S016 同按时间精通缩放。
            SkillId::S012 | SkillId::S013 | SkillId::S016 => time_scale,
            _ => 1.0,
        };
        return Some(stats.max_distance * Fix64::from_num(scale));
    }
    match id {
        SkillId::S008 if !alt => Some(Fix64::from_num(1200.0)),
        SkillId::S009 => Some(Fix64::from_num(700.0 * (1.0 + 0.1 * time_mastery as f64))),
        SkillId::S014 => Some(Fix64::from_num(700.0 * (1.0 + 0.1 * time_mastery as f64))),
        _ => match def.effect {
            // S002 闪电：JASS `jb 600*(1+.15ei)`。
            SkillEffect::W098bBolt { range, .. } => Some(range * Fix64::from_num(heavy_scale)),
            SkillEffect::Warlock098b { proj, speed, life, .. } => {
                let scale = if matches!(id, SkillId::S003 | SkillId::S004) {
                    heavy_scale
                } else {
                    time_scale
                };
                match proj {
                    W098bProjKind::Boomerang => Some(Fix64::from_num(800.0 * heavy_scale)),
                    _ => Some(speed * life * Fix64::from_num(scale)),
                }
            }
            _ => None,
        },
    }
}

/// 权威模拟使用的最远施法距离（只含“真正的施法距离限制”）。
/// 与 [`cast_max_distance`] 区分：后者还包含投射物航程（仅用于指示线）。
pub fn cast_range_limit(
    id: SkillId,
    alt: bool,
    level: u32,
    time_mastery: u32,
) -> Option<Fix64> {
    let def = if alt {
        DefTable::def_alt(id).unwrap_or_else(|| DefTable::def(id))
    } else {
        DefTable::def(id)
    };
    let stats = def.stats_at(level);
    let time_scale = 1.0 + 0.1 * time_mastery as f64;
    match id {
        SkillId::S008 if !alt => Some(Fix64::from_num(1200.0)),
        SkillId::S009 | SkillId::S014 => {
            Some(Fix64::from_num(700.0 * (1.0 + 0.1 * time_mastery as f64)))
        }
        SkillId::S011 => (stats.max_distance > Fix64::ZERO).then_some(stats.max_distance),
        SkillId::S012 if alt => None,
        SkillId::S012 | SkillId::S013 => {
            (stats.max_distance > Fix64::ZERO)
                .then_some(stats.max_distance * Fix64::from_num(time_scale))
        }
        _ => None,
    }
}

pub struct DefTable;

impl DefTable {
    
    /// 形态 B 定义（098c sC 20 级数据下半段，B4 形态切换批/D13 #7）：
    /// 配置期 A/B 免费切换（用户定则），对局中不切换。无形态技能返回 None。
    pub fn def_alt(id: SkillId) -> Option<SkillDef> {
        Self::warlock098b_def_alt(id)
    }

    /// 该技能是否有 B 形态（学习界面显示「B 切换形态」用）。
    pub fn has_alt(id: SkillId) -> bool {
        Self::def_alt(id).is_some()
    }

    /// 按形态取定义（alt=false 形态 A / true 形态 B）。
    pub fn def_for(id: SkillId, alt: bool) -> SkillDef {
        if alt {
            Self::def_alt(id).unwrap_or_else(|| Self::def(id))
        } else {
            Self::def(id)
        }
    }

    pub fn def(id: SkillId) -> SkillDef {
        // 098b 名册：数值已是 war3 尺度（port_spec_098b.json），直通返回，不经 legacy 缩放。
        if let Some(d) = Self::warlock098b_def(id) {
            return d;
        }
        legacy_scale_def(Self::raw_def(id))
    }

    /// 中性技能名：去掉形态后缀 `·xxx`（如 `分裂弹·目标` → `分裂弹`）。
    /// 用于外层列表 / HUD——不绑定具体形态，避免形态名随切换闪变、产生歧义；
    /// 具体形态（含后缀）见 `def_for`。无 `·` 的技能名原样返回。
    pub fn neutral_name(id: SkillId) -> &'static str {
        let n = Self::def(id).name;
        // split_once 在字符边界切分，避免 · 是多字节字符时按字节下标切片越界
        match n.split_once('·') {
            Some((a, _)) => a,
            None => n,
        }
    }

    /// 形态名后缀：去掉中性前缀后的 `·xxx` 部分（如 `分裂弹·目标` → `目标`、`分裂弹·区域` → `区域`）。
    /// 无 `·` 的技能返回空串。供 HUD 角标显示当前形态名用。
    pub fn form_suffix(id: SkillId, alt: bool) -> &'static str {
        let full = Self::def_for(id, alt).name;
        // split_once 在字符边界切分，避免 · 是多字节字符时按字节下标切片越界（曾误用 find+[i+1..] 导致 panic）
        match full.split_once('·') {
            Some((_, s)) => s,
            None => "",
        }
    }

    /// 技能描述（学习界面点击技能后展示）。
    ///
    /// 文案来源：`术士之战技能说明整理.md`（43 张游戏内提示框截图逐张转录）。
    /// 有多形态的技能会写明各模式名称，与 `has_alt` / 形态切换对应。
    ///
    /// 只覆盖 098c 可购名册（`SkillTree::skills_in_tree`），其余回落为「暂无描述」——
    /// 刻意不塞进 `SkillDef` 字段，避免改动全部 ~70 个 `raw_def` 分支。
    pub fn desc(id: SkillId) -> &'static str {
        use SkillId::*;
        match id {
            S000 => "投出火球，命中敌人造成伤害；会被柱子挡下（不反弹）。",
            S001 => "以自身为中心爆发冲击波（半径 250），伤害并击退范围内敌人；施放需自伤（最低留 0.5 血）。",
            // C 栏位
            S005 => "短时间反弹来袭弹体与冲撞，可挣脱锁链。",
            S006 => "回到施法时的位置，恢复血量和动量并降低张力。基础延迟 3.6 秒，致死伤害可提前触发。挣脱锁链并清除减益。",
            S007 => "短时间移速 +35；吸收最多 50% 来袭伤害并转为移速；可挣脱锁链。",
            S022 => "（098c 未实装：S011 瞬移的隐藏 B 形态占位）",
            // D 栏位
            S002 => "释放一道闪电，命中首个敌人造成伤害；会被柱子反射，可引爆己方火球。",
            S003 => "发射追踪弹：命中敌人直伤；被自己撞上则爆炸并加速（4s），撞到队友则穿过。",
            S004 => "投出回旋镖，命中敌人造成伤害后飞回施法者。",
            S023 => "（非 098c 技能：098c 名册无电弧，已停用）",
            // E 栏位（两种模式）
            S008 => "召唤流星。两种模式：陨石（从天而降轰炸目标点）/ 岩浆（向前滚动的巨石，可被弹体推大，接触使其减速）。",
            S009 => "投出分裂弹。两种模式：分裂弹·目标（命中敌人或到点后向前分裂）/ 分裂弹·区域（飞行途中持续散发小弹）。",
            S010 => "短时间隐身并加速。两种模式：疾风步·冲锋（撞敌造成伤害并现身）/ 疾风步·隐身（撞敌不现身）。",
            // R 栏位（两种模式）
            S011 => "闪现到目标点。两种模式：瞬间移动 / 瞬间移动·镜像（冷却更快）。",
            S012 => "短时间高速冲刺。两种模式：冲撞·突击（撞向目标并伤害首个敌人）/ 冲撞·凤凰（冲刺中可转向）。",
            S013 => "发射弹体换位。两种模式：移形换位·置换（命中敌人与其换位；未命中则瞬移到落点）/ 移形换位·搬运（到达后传送你过去，撞柱则与柱换位）。",
            // T 栏位（两种模式）
            S014 => "发射汲取弹。两种模式：汲取·减速（敌减速 / 友加速）/ 汲取·削弱（令敌人伤害 ×0.5）。",
            S015 => "喷射火球。两种模式：火焰喷射·流射（连续射出）/ 火焰喷射·簇射（一次射出）。",
            S016 => "发射弹跳弹。两种模式：弹跳弹（目标间弹跳，每跳伤害 ×0.75）/ 弹跳弹·充能（命中刷新冷却）。",
            // Y 栏位（两种模式）
            S017 => "禁锢对手。两种模式：禁锢·缠绕（定身并禁施法）/ 禁锢·沉默（逐技能槽沉默并打断锁链）。",
            S018 => "操控引力。两种模式：引力·暗物质（吸引周围弹体与术士并造成伤害）/ 引力·力场（持续伤害敌人，友军进入则回血）。",
            S019 => "射出锁链：命中后持续造成伤害。两种模式：锁链·钩引（把命中的敌人拉向你；链到柱子则把你拉向柱子；也能钩队友）/ 锁链·红链（把你拉向敌人；目标为队友/柱子时沿链附加红色闪电切割敌人并令你加速）。链接中按 Y（S031）可释放/诱导。",
            // F 槽角色技能（098c 三招同源模板；非商店可购，见 §17）
            S020 => "以自身为中心爆发递进冲击波（半径 300/300/400、伤害 11/12/14），并短暂提升移速、断链；施放自伤 20。",
            S021 => "以自身为中心伤害周围术士（含自己；伤害 = 10+鲜血之剑）；治疗并增益附近队友（回血、减伤、移速 +60 4 秒）。",
            _ => "（暂无描述）",
        }
    }

    /// 技能**等级上限**（098c）= `1`（购买授予）+ **升级研究上限 N**。
    /// N 取 JASS `kf` 里 `SetPlayerTechMaxAllowed(uO,'R00P'…)` 的**运行时**值（6/5/4/…），
    /// **不是** w3q 的 `glvl`——脚本会覆盖对象默认（例：`R002` 对象 `glvl=11`，但 init `SetPlayerTechMaxAllowed('R002',9)`）。
    /// 乔丹之石（`T000`–`T006`，`Hf`）每次给对应槽研究上限 **+2**；由 `PlayerProfile.cap_bonus_for_skill`
    /// 追加到 base 之上（`cap_bonus = 2 × jordan_breaks[slot]`）。
    /// 详见 `ECONOMY_RECHECK.md` §4「已解决：glvl vs 实际上限」。未列入者（旧版遗留）按 20。
    pub fn max_level(id: SkillId) -> u32 {
        match id {
            // 火球：init `SetPlayerTechMaxAllowed('R002',9)`（war3map.j 9960）→ base 10。
            SkillId::S000 => 10,
            // 研究上限 6 → base 7（S002/S003/S004/S011/S012/S019）。
            SkillId::S002 => 7,
            SkillId::S003 => 7,
            SkillId::S004 => 7,
            SkillId::S011 => 7,
            SkillId::S012 => 7,
            SkillId::S019 => 7,
            // 研究上限 5 → base 6（S005/S006/S007/S008/S009/S010/S013/S014/S015/S016/S017）。
            SkillId::S005 => 6,
            SkillId::S006 => 6,
            SkillId::S007 => 6,
            SkillId::S008 => 6,
            SkillId::S009 => 6,
            SkillId::S010 => 6,
            SkillId::S013 => 6,
            SkillId::S014 => 6,
            SkillId::S015 => 6,
            SkillId::S016 => 6,
            SkillId::S017 => 6,
            // 研究上限 4 → base 5。
            SkillId::S018 => 5,
            SkillId::S023 => 1, // 非 098c，已停用
            // F 槽（天罚/灾变/虔诚）：非研究链，保留占位档数。
            SkillId::S020 => 4,
            SkillId::S021 => 4,
            SkillId::S001 => 4,
            _ => 20,
        }
    }

    /// 098b 名册定义（M1：S000/S003/S004）。每个条目的数值都注明 spec 来源，
    /// 改动前先回 `port_098b/data/port_spec_098b.json` 与 `01_技能/abilities_consolidated_098b.md` 对账。
    fn warlock098b_def(id: SkillId) -> Option<SkillDef> {
        use SkillEffect::*;
        let def = match id {
            // S000 火球（098c `Ab` 10537；命中 `Vi=ib` 10283；带杖 `Xi=ab` 10323 / `Oi=Eb` 10394；
            // 销毁 `Ri=Xb` 10465 / `Ii=Ob` 10489；到期 `Ei=Rb` 10513 / `Ai=Ib` 10525）
            // · 弹体：speed 1000 / radius 25 / `ev=(1+.1*ei)` —— **时间精通 +10%/级，不是 +15%**。
            // · 命中（无杖）：`mI(nr,Vr, 6.3+0.7*Xv, 1)` → 伤害 6.3+0.7L、**击退 100%**、**无点燃**。
            // · 带**火焰法杖**（物品 13：`iV[$D+24*ri]`；`$D`=13）：命中改用 `ab`：
            //   直伤 **5+0.5L**，并附加燃烧：总伤 `2.5*(1.2+0.2L)` = **3+0.5L**、时长 `2.5*jn`
            //   （`yO` 存 `de=总量/时长*.25`，`oR` 每 0.25s 跳一次 → 总量准确）。
            // · 远程精通 `xi>0`：弹体被**打掉**时（命中/撞柱 → `IA` → `Jv=Xb`）在命中点 AoE：
            //   半径 `pe*(1+.12xi)` = **160×(1+0.12xi)**、伤害同直伤、衰减 `×(0.15xi+(1-0.15xi)*(1-d/r))`；
            //   **自然到寿（`Gv=Rb`）不炸**（`Gv`/`Jv` 是两回事）。
            SkillId::S000 => SkillDef {
                id,
                tree: SkillTree::G,
                name: "火球",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(1000.0),
                    radius: Fix64::from_num(25.0),
                    life: Fix64::from_num(1.0),
                    kb_ji: Fix64::ONE, // 098c `mI(nr,Vr,...,1)`
                    ignite: None,      // 098c：无杖火球**不点燃**（点燃是火焰法杖专属）
                    blast: None,       // 运行时按 `xi` 注入（见 world.rs 生成处）
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 4.8,
                    // growth 语义 = base + delta×(L-1)：gX = 6.3+0.7×L（L 从 1 起）→ L1=7.0。
                    damage_base: 7.0,
                    damage_delta: 0.7,
                    // 火焰法杖燃烧总量 = 2.5*(1.2+0.2L) = 3+0.5L（`ab` 的 `ZO`）→ L1=3.5。
                    extra_base: 3.5,
                    extra_delta: 0.5,
                    ..DEF_ZERO
                },
            },
            // S003 追踪弹（D 键）——spec: CD 15→9.5（9 级，步长 -0.6875）；speed 900 / radius 29；
            // life 4.5*(1+1.5*.1*oi)=4.5s。w3a「Damage: N + range」中的 range = 098c `Ur`
            // （D 槽法术等级计数）：因 R009/R005/R00Z 互斥，玩家只持有一个 D 槽技能，Ur≡本技能等级，
            // 已等价于 per-level `7+1×(L-1)`，无需共享计数或距离项（详见审计文档 §2.2.3 / 已知冲突台账）。
            SkillId::S003 => SkillDef {
                id,
                tree: SkillTree::D,
                name: "追踪弹",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Homing,
                    speed: Fix64::from_num(900.0),
                    radius: Fix64::from_num(29.0),
                    life: Fix64::from_num(4.5),
                    // 098c `lb`：命中同主（自撞）为 AoE，`tI(...,1.3,...)`（`Hr` 分支为 `TI(...,1,...)`）。
                    // 本值即**敌方直击**的击退系数；**自撞分支的 AoE**（击退 1.0、半径 `78√(14+xi)`、地板 `.5`）
                    // 由 world.rs 生成处为 S003 **注入 `blast`** 承担（无 `homing_self` 这个符号）。
                    kb_ji: Fix64::from_num(1.3),
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 15.0,
                    cooldown_delta: -0.6875,
                    cooldown_levels: Some(&[15.0, 13.5, 12.5, 12.0, 11.5, 11.0, 10.5, 10.0, 9.5]), // w3a acdn 实证
                    // 伤害（098c JASS `Bb(...,cX)` 处 `cX = 6 + 1*Ur`，`war3map_pretty.j` 10921）：
                    // `Ur` 为 D 槽法术等级计数，解锁科技（R005）即 +1、每次升级再 +1 → Ur = 等级 L，
                    // 故伤害 = `6 + L`，与 w3a tooltip（L1 7.0 … L9 15.0）逐档吻合。
                    // per-level = base 7.0 / delta 1.0（旧版误作 `7 + Ur` → base 8.0，已修正）。
                    damage_base: 7.0,
                    damage_delta: 1.0,
                    ..DEF_ZERO
                },
            },
            // S004 回旋镖（D 键）——spec: CD 16→8.2（9 级，步长 -0.975）；radius 38；
            // 伤害 gX = 7.2+.8×Xv（=098c 逐档 tooltip L1 7.2 / L9 13.6，端点已对齐）+ qI 距离衰减（098c Zb，TODO 待解析）；
            // 运动学对齐 098c Ub：前向初速 1500/s、出程距离 = 点击距离 clamp[300, 800×(1+0.15×时间精通)]，
            // 前向匀减速到出程点归零后回程；横向侧偏 ±300/s 左右交替。
            SkillId::S004 => SkillDef {
                id,
                tree: SkillTree::D,
                name: "回旋镖",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Boomerang,
                    speed: Fix64::from_num(1500.0),
                    radius: Fix64::from_num(38.0),
                    life: Fix64::from_num(1.6),
                    kb_ji: Fix64::from_num(0.95), // 098c `Sb`：`local real PI=.95`（11352）→ `mI(...,PI)`
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 16.0,
                    cooldown_delta: -0.975,
                    cooldown_levels: Some(&[16.0, 13.9, 12.5, 11.7, 11.0, 10.3, 9.6, 8.9, 8.2]), // w3a acdn 实证
                    // gX = 6.4+0.8×L → L1=7.2。
                    damage_base: 7.2,
                    damage_delta: 0.8,
                    ..DEF_ZERO
                },
            },
            // S002 闪电（D 键）——detailed hb：伤害 DX=6+1×Wr（随等级，growth.damage L1=7），
            // 射程 (1+0.15*oi)×600 = 600（oi=0）；CD 16.5→12（9 级，步长 -0.5625）。
            SkillId::S002 => SkillDef {
                id,
                tree: SkillTree::D,
                name: "闪电",
                needs_point: true,
                effect: W098bBolt { range: Fix64::from_num(600.0), kb_ji: Fix64::from_num(0.95) }, // 098c `Bb` 命中：`mI(cb,db,cX,.95)`（10821）
                growth: SkillGrowth {
                    cooldown_base: 16.5,
                    cooldown_delta: -0.5625,
                    cooldown_levels: Some(&[16.5, 15.5, 15.0, 14.5, 14.0, 13.5, 13.0, 12.5, 12.0]), // w3a acdn 实证
                    damage_base: 7.0,
                    damage_delta: 1.0,
                    ..DEF_ZERO
                },
            },
            // S008 陨石（E 键）——spec：CD 20→16.5（16 个 CD 档/max 20 级，M1 按 20 级线性步长 -0.183）；
            // speed 400 / radius 72 / life 2s / cast_range 1200 / aoe 200；
            // detailed XB：KI($A+2*Xv, .8)，$A=10 → gX=10+2L（L1=12）；灼烧 nB 时长 4s（数值未解码，TODO M2）。
            SkillId::S008 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "陨石", // 形态 A（B=岩浆）
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(400.0), // 098c iB: real speed = click_dist/1.35 (see world.rs), 400 fallback
                    radius: Fix64::from_num(72.0),
                    life: Fix64::from_num(1.35),   // 098c iB: ev=1.35
                    kb_ji: Fix64::from_num(0.75), // 098c `oB`: `mI(nr,gX,Zb(...),.75)`（11581）
                    // 陨石落点走 `ProjectileKind::DelayedBlast`（无飞行弹体）：以下字段仅供 `stats` 取值。
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 20.0,
                    cooldown_delta: -0.5, // 098c: 20->16.5 (8 lv)
                    cooldown_levels: Some(&[20.0, 19.5, 19.0, 18.5, 18.0, 17.5, 17.0, 16.5]), // w3a acdn 实证
                    damage_base: 14.0,
                    damage_delta: 2.0,   // 098c `Zb = 12+2L`（L 1-based → L1=14）
                    // 灼烧时长 4*jn（durations S008）→ debuff 与灼烧场共用。
                    duration_base: 4.0,
                    ..DEF_ZERO
                },
            },
            // S009 分裂弹（E 键）——098c（w3a_strings.txt）：CD 30→20（逐档表见下）、伤害 3.0→6.5（8 级，+0.5/级）。
            // max_level=8（098c 基础档数）；damage_delta 即原斜率 0.5（曾按 20 级 camp2 写成 0.1842，已废弃）。
            // radius 50、kb_ji 1.4、speed 700（098c 目标形态 GB）。
            SkillId::S009 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "分裂弹·目标", // 形态 A（B=区域）
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(700.0), // 098c GB：目标形态 700（原 900 系误估）
                    radius: Fix64::from_num(50.0),
                    life: Fix64::from_num(2.0),
                    kb_ji: Fix64::from_num(1.4),
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 30.0,
                    cooldown_delta: -1.4286, // 098c：30→20（8 档，原斜率）
                    cooldown_levels: Some(&[30.0, 27.0, 25.0, 24.0, 23.0, 22.0, 21.0, 20.0]), // 098c 逐档
                    damage_base: 3.0,
                    damage_delta: 0.5,       // 098c：3.0→6.5（8 档，+0.5/级，原斜率）
                    ..DEF_ZERO
                },
            },
            // S014 汲取·减速（A 形态，098c `vc` 13308 / 生成 `ac` 13263）——speed 700 / radius 27 / `xv=1`；
            // 命中：`vc`（本文件 world.rs 的 DrainSlow 分支）——敌：移速 −70（Kr，到期归还）+ 真伤 5+L + 回血球；友：+70 移速 + 治疗。
            // 射程（098c `Xr=(1+.1*ei[ri])*700`、`ev=Rr/700`）：**飞到点击点就到期**（最远 700×(1+.1ei)），
            // 到期由 `Gv=Mi=rc`（13173）重定向到最近的非施法者对象，以 600/s 继续飞 `(1+.1ei)×7/6` 秒。
            // `life` 仅作**无点目标时的回退**（正常生成时由 world.rs 按点击距离重算）；1.0 = 700/700。
            SkillId::S014 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "汲取·减速",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(700.0),
                    radius: Fix64::from_num(27.0),
                    life: Fix64::from_num(1.0),
                    kb_ji: Fix64::from_num(0.2), // 098c `mI(nr,Vr,ZO,.2)`（13009）→ 20% 击退
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::DrainSlow,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Drain）：伤害 6→13、持续时间 4→11、CD 22→16.5（均 8 级）。
                    // max_level=8，delta 取原斜率：伤害 1.0/级、持续 1.0/级、CD 逐档表。
                    cooldown_base: 22.0,
                    cooldown_delta: -0.7857, // 098c: 22->16.5 (8 lv)
                    cooldown_levels: Some(&[22.0, 20.0, 19.0, 18.5, 18.0, 17.5, 17.0, 16.5]),
                    damage_base: 6.0,
                    damage_delta: 1.0,       // 098c: 6->13 (8 lv)
                    duration_base: 4.0,
                    duration_delta: 1.0,     // 098c: 4->11 (8 lv)
                    ..DEF_ZERO
                },
            },
            // S015 火焰喷射·流射（T 键形态 A，098c `Ac`/`Xc`）——每 0.08s 一发摆射；
            // **098c 代码**：speed `$4B0*.03`=1200/s、射程 `1000·(1+.1ei)`、半径 22、单发 `2.4+0.2·Xv`。
            // （旧值 speed 700 / 射程 360 系占位，与 098b/098c 均不符。）
            // **098c（w3a_strings.txt Fire Spray，8 档）**：单发 2.6→4.0（+0.2/级）；
            //   missiles 6→13、cooldown 16→9（逐档表）、knockback 60%。
            // 连发数走 `extra_base/extra_delta`（SkillGrowth 通用槽，Sweep 原不使用）→ `stats.extra`。
            SkillId::S015 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "火焰喷射·流射",
                needs_point: true,
                effect: Sweep {
                    bullet_speed: Fix64::ZERO, // stats.speed 生效（growth.speed_base）
                    damage: Fix64::ZERO,       // stats.damage 生效
                    count: 6,                  // L1 值；随等级成长见 growth.extra_*
                    cadence: 0.08,
                    turn_step: 0.3,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Fire Spray 完整 8 档）：单发 2.6→4.0、missiles 6→13、CD 16→9。
                    // max_level=8，delta 取原斜率：伤害 0.2/级、连发 1.0/级、CD 逐档表。
                    cooldown_base: 16.0,
                    cooldown_delta: -1.0,    // 098c: 16->9 (8 lv)
                    cooldown_levels: Some(&[16.0, 15.0, 14.0, 13.0, 12.0, 11.0, 10.0, 9.0]),
                    damage_base: 2.6,
                    damage_delta: 0.2,       // 098c: 2.6->4.0 (8 lv)
                    // 098c `Xc`：速度 `$4B0*.03` = **1200/s**（与 098b 一致）；
                    // 寿命 `(1+.1ei)/1.2` ⇒ 射程 = 1200·寿命 = **`1000·(1+.1ei)`**。
                    speed_base: 1200.0,
                    max_distance_base: 1000.0,
                    // 098c: missiles 6->13 (8 lv)
                    extra_base: 6.0,
                    extra_delta: 1.0,
                    ..DEF_ZERO
                },
            },
            // S016 弹跳弹（T 键）——098c（w3a_strings.txt Bouncer）：CD 20→13（逐档表）、伤害 6→13（+1/级，8 级）、
            // range 750+150L（L1=900、L8=1950）。max_level=8，delta 取原斜率。
            // speed 900 / radius 38（098c `Gc` 13896 `Rv[Nb]=38`）/ 每跳重置射程；每跳衰减 **×0.75**（`gc` 13833 的 `set gv[nr]=.75*gv[nr]`）。
            // 注：tooltip 写 “reduced by 20%” 但代码是 ×0.75（20% vs 25%）——**代码是真值**。
            // detailed gc（基础形态）：KI(gv×(5+Xv))（gv 未解码取 1 → gX=5+L，L1=6，与 098c 每级 +1 完全吻合）。
            SkillId::S016 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "弹跳弹",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Bounce,
                    speed: Fix64::from_num(900.0),
                    radius: Fix64::from_num(38.0), // 098c Gc: r38
                    life: Fix64::from_num(1.0),
                    kb_ji: Fix64::from_num(1.15), // 098c `gc`：`mI(nr,Vr,gv*(5+L),1.15)`
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    cooldown_base: 20.0,
                    cooldown_delta: -1.0,    // 098c: 20->13 (8 lv)
                    cooldown_levels: Some(&[20.0, 19.0, 18.0, 17.0, 16.0, 15.0, 14.0, 13.0]),
                    damage_base: 6.0,
                    damage_delta: 1.0,       // 098c: 6->13 (8 lv, +1/lv)
                    // 098c Gc: range 750+150L (L1=900, L8=1950)
                    max_distance_base: 900.0,
                    max_distance_delta: 150.0,
                    ..DEF_ZERO
                },
            },
            // ===== M2 批次B：位移/增益系（数值来源 spec/control/durations，见各条目注释） =====
            // S005 反射盾（C 键）——098c 校准（w3a_strings.txt Reflect，9 档）：CD 25→14（步长 -1.375）；
            // 持续 2.8→4.2（9 档）→ duration_delta=(4.2-2.8)/8=0.175（原 0.2 使 L9=4.4，略超 098c 的 4.2）。
            SkillId::S005 => SkillDef {
                id,
                tree: SkillTree::C,
                name: "反射盾",
                needs_point: false,
                effect: W098bUtility { kind: W098bUtilKind::Reflect, speed: Fix64::ZERO, max_distance: Fix64::ZERO },
                growth: SkillGrowth {
                    cooldown_base: 25.0,
                    cooldown_delta: -1.375, // 098c: 25->14 (9 lv)
                    cooldown_levels: Some(&[25.0, 22.5, 20.5, 19.0, 18.0, 17.0, 16.0, 15.0, 14.0]), // w3a acdn 实证
                    duration_base: 2.8,
                    duration_delta: 0.2,    // 098c JASS (2.6+0.2L)*jn -> L1=2.8
                    // w3a tooltip 实证：L9 与 L8 同为 4.2（098c 在顶级封顶）。
                    duration_levels: Some(&[2.8, 3.0, 3.2, 3.4, 3.6, 3.8, 4.0, 4.2, 4.2]),
                    ..DEF_ZERO
                },
            },
            // S006 时光回溯（C 键）——spec：CD 22→12（8 级，步长 -1.4286）；delay=3.6*jn 恒定。
            SkillId::S006 => SkillDef {
                id,
                tree: SkillTree::C,
                name: "时光回溯",
                needs_point: false,
                effect: W098bUtility { kind: W098bUtilKind::Rewind, speed: Fix64::ZERO, max_distance: Fix64::ZERO },
                growth: SkillGrowth {
                    cooldown_base: 22.0,
                    cooldown_delta: -1.4286,
                    cooldown_levels: Some(&[22.0, 19.5, 17.5, 16.0, 15.0, 14.0, 13.0, 12.0]), // w3a acdn 实证
                    duration_base: 3.6,
                    ..DEF_ZERO
                },
            },
            // S007 急行（C 键）——098c（w3a_strings.txt absorb，8 档）：CD 21 恒定、dur 7.0→12.6（+0.8/级）。
            // 移速 +35（war3 加法 → 乘数 1+35/210）；由 `BuffKind::FlatSpeed` 实现。
            SkillId::S007 => SkillDef {
                id,
                tree: SkillTree::C,
                name: "急行",
                needs_point: false,
                effect: W098bUtility {
                    kind: W098bUtilKind::Haste,
                    // 098c `KR`：`gR(ii, hR(ii)+35)` → **平加** +35 移速（非倍率）。此字段承载平加量。
                    speed: Fix64::from_num(35.0),
                    max_distance: Fix64::ZERO,
                },
                growth: SkillGrowth {
                    // 098c：CD 21 恒定（全 8 档均显示 21）。
                    cooldown_base: 21.0,
                    cooldown_delta: 0.0,
                    duration_base: 7.0,
                    duration_delta: 0.8, // 098c: 7.0->12.6 (8 lv, +0.8/lv)
                    ..DEF_ZERO
                },
            },
            // S010 疾风步（E 键）——098c（w3a_strings.txt WindWalk Charge，8 级，逐档 CD）；dur=3.1*jn（基础形态）；
            // 隐身 +200 移速（乘数 1+200/210）；破隐一击（bA 复合 KI）已在碰撞结算实现：
            // 门控 `xi[id]>0`（xi=远程精通，非蓝量）——有点远程精通时，隐身下接触命中
            // 才追加一笔同级伤害后解除隐身；未点则只有基础单笔伤害。
            // **098c（w3a_strings.txt WindWalk Charge）**：背刺伤害 5.4→11（8 级，+0.8/级）；
            // detailed 的「4.6+0.8L」基准偏低（L1 应为 5.4）→ 以工具提示为准。max_level=8，delta 取原斜率 0.8。
            SkillId::S010 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "疾风步·冲锋", // 形态 A（B=隐身）
                needs_point: false,
                effect: W098bUtility {
                    kind: W098bUtilKind::Charge,
                    // 098c `RB`：`gR(ii,hR(ii)+Dr)`，`Dr=$C8=200` → **平加** +200。
                    speed: Fix64::from_num(200.0),
                    max_distance: Fix64::ZERO,
                },
                growth: SkillGrowth {
                    cooldown_base: 30.0,
                    cooldown_delta: -1.857, // 098c: 30->17 (8 lv)
                    cooldown_levels: Some(&[30.0, 26.0, 23.0, 21.0, 20.0, 19.0, 18.0, 17.0]),
                    duration_base: 3.1,
                    // 背刺伤害 5.4->11（8 档，+0.8/级）
                    damage_base: 5.4,
                    damage_delta: 0.8,
                    ..DEF_ZERO
                },
            },
            // S011 瞬间移动（R 键）——spec：CD 16→5.5（9 级，步长 -1.3125）；距离 700+70*Yr → L1 770。
            SkillId::S011 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "瞬间移动",
                needs_point: true,
                effect: W098bUtility { kind: W098bUtilKind::Blink, speed: Fix64::ZERO, max_distance: Fix64::from_num(770.0) },
                growth: SkillGrowth {
                    cooldown_base: 16.0,
                    cooldown_delta: -1.3125,
                    cooldown_levels: Some(&[16.0, 13.5, 11.5, 10.0, 9.0, 8.0, 7.0, 6.0, 5.5]), // w3a acdn 实证
                    max_distance_base: 770.0,
                    max_distance_delta: 70.0,
                    ..DEF_ZERO
                },
            },
            // S012 冲撞（R 键）——098c（w3a_strings.txt Thrust）：伤害 5.4→8.6、CD 16.5→7.0、射程 700→1100（均 9 级）。
            // max_level=9，delta 取原斜率：CD 逐档表、伤害 0.4/级、射程 50/级。
            // 速度 Hr=1300/s 恒定；命中 0.5s 定身；伤害 bA 三段公式 M1 简化为线性。
            SkillId::S012 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "冲撞·突击",
                needs_point: true,
                effect: W098bUtility { kind: W098bUtilKind::Dash, speed: Fix64::from_num(1300.0), max_distance: Fix64::from_num(700.0) },
                growth: SkillGrowth {
                    cooldown_base: 16.5,
                    cooldown_delta: -1.1875, // 098c: 16.5->7 (9 lv)
                    cooldown_levels: Some(&[16.5, 14.5, 13.0, 12.0, 11.0, 10.0, 9.0, 8.0, 7.0]),
                    max_distance_base: 700.0,
                    max_distance_delta: 50.0, // 098c: 700->1100 (9 lv)
                    damage_base: 5.4,
                    damage_delta: 0.4,        // 098c: 5.4->8.6 (9 lv)
                    ..DEF_ZERO
                },
            },
            // S013 移形换位（R 键）——098c（w3a_strings.txt Swap）：CD 16→6（8 级）、射程 900×(1+0.1ei)（基础 900）。
            // max_level=8，delta 取原斜率（CD (6-16)/7=-1.4286/级）。098c MB 为弹体：speed 1700/radius 40，
            // 命中后换位（已按弹体实现）。
            SkillId::S013 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "移形换位·置换",
                needs_point: true,
                effect: Warlock098b {
                    // 098c `MB`：弹体速度 1700、半径 40、射程 900×(1+.1ei)；命中敌人 → 互换位置。
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(1700.0),
                    radius: Fix64::from_num(40.0),
                    life: Fix64::from_num(900.0 / 1700.0),
                    kb_ji: Fix64::ONE,
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::SwapTarget,
                },
                growth: SkillGrowth {
                    cooldown_base: 16.0,
                    cooldown_delta: -1.4286, // 098c: 16->6 (8 lv)
                    cooldown_levels: Some(&[16.0, 13.5, 11.5, 10.0, 9.0, 8.0, 7.0, 6.0]), // w3a acdn 实证
                    max_distance_base: 900.0, // 098c MB: range 900 (was 660)
                    ..DEF_ZERO
                },
            },
            // ===== M2 批次C：场/线控制系 =====
            // S017 禁锢·缠绕（Y 键）——098c 缠绕分支（`rC` 弹 / `eC` 命中 / `yc` 禁锢）：
            // CD 25→10（逐档表）、持续 `(4+.25*abilityLevel)` = **4.25→6.0**（`yc`，非 tooltip 的 4.5→6.25）。
            // speed 1000 / radius 39 / ev 1.1（`rC`）。**命中无任何直接伤害**（`eC` 只调 `yc`）——故 damage=0。
            // `xi>0` 时命中点 AoE 禁锢附近非友军（半径 `170√(1+.3xi)`，见 world.rs `Cripple`）。
            // ⚠ 098c 的「沉默」是**另一分支**（CD 16→12.5、5s 恒定），对应 **S017B**，勿与缠绕混淆。
            SkillId::S017 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "禁锢·缠绕",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(1000.0), // 098c rC: speed 1000
                    radius: Fix64::from_num(39.0),  // 098c rC: r39
                    life: Fix64::from_num(1.1),     // 098c rC: ev=1.1
                    kb_ji: Fix64::ONE,
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Cripple,
                },
                growth: SkillGrowth {
                    // CD 25→10（逐档表，098c 原斜率）；持续由 `yc` 代码定 = 4.25→6.0。
                    cooldown_base: 25.0,
                    cooldown_delta: -2.1428, // 098c: 25->10 (8 lv)
                    cooldown_levels: Some(&[25.0, 21.0, 18.0, 16.0, 14.5, 13.0, 11.5, 10.0]),
                    // damage 保持 0（098c `eC` 无 `mI`，只有禁锢 `yc`）。
                    // 098c `yc`：`vC=(4+.25*GetUnitAbilityLevel(...,'S017'))*jn攻/jn受` → L1=4.25 … L8=6.0。
                    duration_base: 4.25,
                    duration_delta: 0.25,
                    ..DEF_ZERO
                },
            },
            // S018 引力（Y 键）——098c：CD 25 恒定、黑洞伤害 0.3→1.7、Force 12→19（8 档）；aoe 200 / 漩涡 5s。
            // 复用现有 GravityZone 原型（飞行场沿途吸拉）——speed/radius/duration/range 读 growth（stats）。
            // 吸引力（098c Force 12→19）走 growth.extra_*，由 world.rs 施法分支读入 pull_speed；
            // effect.pull_speed 仅作 L1 兜底（=12）。098b 升级版为「落点原地漩涡」，差异 TODO M2 后续标定。
            SkillId::S018 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "引力·暗物质",
                needs_point: true,
                effect: GravityZone {
                    speed: Fix64::ZERO,
                    // 吸引力（098c Force）：L1=12；逐级缩放走 growth.extra_*（见 world.rs 施法分支）。
                    pull_speed: Fix64::from_num(12.0),
                    radius: Fix64::ZERO,
                    life: 0.0,
                    range: Fix64::ZERO,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Gravity）：CD 26 恒定（w3a acdn 实证，20 档均 26）。
                    cooldown_base: 26.0,
                    // 黑洞伤害（098c `hc`→`hI`）：每 tick `0.1+0.2×等级`，但**受 `je` 门控**。
                    // `je` 由 `Ke` 计数器每 6 tick 开一次（见 JASS 主循环）→ 实际每 **0.18s** 一次。
                    // 故这里存**每秒 DPS**：`(0.3+0.2×(L-1)) / 0.18`。
                    damage_base: 0.3 / 0.18,   // L1 ≈ 1.667/s
                    damage_delta: 0.2 / 0.18,  // +1.111/级
                    // 吸引力（098c Force）：12→19（+1/级，8 档）；走 stats.extra 由 world.rs 读入 pull_speed
                    //（effect 的 pull_speed 不随等级成长，仅作 L1 兜底）。单位与 098c Force 一致。
                    extra_base: 12.0,
                    extra_delta: 1.0,        // 098c: Force 12->19 (8 lv)
                    // speed 850 是 098b 弹体飞行速度（飞向落点）；GravityZone 原型的 speed 是「场漂移速度」
                    // ——语义不同。贴 098b 升级版（落点原地漩涡 5s）取 0（场不漂移）；飞行段弹体化 TODO。
                    speed_base: 400.0,       // 098c Jc: 从施法者飞向落点，速度 400/s（bO 400*.03）
                    // 拉拽半径 600（098c `hc`：`Rr<$57E40`=360000=600²）；
                    // 伤害半径更小（274），在 world.rs 用常量 `DARK_MATTER_DAMAGE_RADIUS` 处理。
                    radius_base: 600.0,
                    // 寿命：098c `Jc` `ev[Nb]=900*(1+.1ei)/400` ≈ 2.25s（×400/s = 900 = range）。
                    duration_base: 2.25,
                    range_base: 900.0,       // 098c Jc: range 900*(1+.1ei)
                    ..DEF_ZERO
                },
            },
            // S019 锁链·钩引（Hook，Y 键）——098c Link（uc）：CD 17→8（9 档）、伤害 0.2→1.8（+0.2/级）；
            // speed 900、radius 35；弹体可撞 class1 术士（含队友）与 class3 柱子（uc: Av[+1]=Av[+3]=true）。
            // 命中后建立链接；蓝链行为（raw war3map.j 4312/4321）：术士→拉目标向施法者；柱子→拉施法者向柱子。
            // 详见 SKILL_ALIGNMENT_LEDGER.md §S019。
            SkillId::S019 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "锁链·钩引",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(900.0), // 098c uc: speed 900
                    radius: Fix64::from_num(35.0),
                    life: Fix64::from_num(2.0),
                    kb_ji: Fix64::ONE,
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::ChainPull,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Link）：CD 17→8（逐档表，9 级）、伤害 0.2→1.8（+0.2/级，9 级）。
                    // max_level=9，delta 取原斜率。
                    cooldown_base: 17.0,
                    cooldown_delta: -1.125, // 098c: 17->8 (9 lv)
                    cooldown_levels: Some(&[17.0, 14.5, 12.5, 11.0, 10.0, 9.5, 9.0, 8.5, 8.0]),
                    // 伤害：098c `hI(nr,Vr,.2×Yr)` 在 `if je` 内 → **每 0.18s** 一次，故存每秒 DPS。
                    damage_base: 0.2 / 0.18,
                    damage_delta: 0.2 / 0.18, // 098c: 每 tick 0.2->1.8 (9 lv) ÷ 0.18
                    duration_base: 0.5,
                    ..DEF_ZERO
                },
            },
            // ===== M2 批次D：AoE 光环系 =====
            // S001 天罚（F 键，普通局唯一 F 技能；术士单位原生，非学习所得）——
            // 098c mC handler：CD 3.0、windup 0.7、半径 250 内衰减 1-d/1000；
            // 伤害 cX = 10 + Zr（Zr=鲜血之剑数，+1/+2）；命中 n 敌 → 回血 (Zr+1)×n（DX）。
            SkillId::S001 => SkillDef {
                id,
                tree: SkillTree::F,
                name: "天罚",
                needs_point: false,
                effect: W098bNova { kind: W098bNovaKind::Smiting, radius: Fix64::from_num(250.0), kb_ji: Fix64::ONE },
                growth: SkillGrowth {
                    windup_base: 0.7,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    ..DEF_ZERO
                },
            },
            // S020 灾变（化身模式 En4 专属 F 技能：化身者 S001 ↔ S020 替换，体型 1.4、半径 50、
            // Gn×1.5、jn×1.2）——098c qC handler：三级递进 300/300/400、伤害 11/12/13（已映射）。
            SkillId::S020 => SkillDef {
                id,
                tree: SkillTree::F,
                name: "灾变",
                needs_point: false,
                effect: W098bNova { kind: W098bNovaKind::Catastrophe, radius: Fix64::from_num(300.0), kb_ji: Fix64::ONE },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt Cataclysm）：伤害 11/12/13（3 级递进）。
                    // Rust max_level=4 → 精确对齐：damage_base 11、delta=(13-11)/3≈0.6667（L4=13）。
                    windup_base: 0.7,
                    cooldown_base: 3.0,
                    damage_base: 11.0,
                    damage_delta: 0.6667,
                    ..DEF_ZERO
                },
            },
            // S021 虔诚（098c 国王山丘模式专属 F 技能：国王 S001 ↔ S021 替换，另获皇冠/光环/
            // 攻速与岩浆 ×0.9 减免）——QC handler：伤敌同天罚（10+血剑，250 衰减）+ 500 内**队友**
            // 回血 cX/2、+60 移速 4s；自伤照旧。队友判定需队伍系统（TODO En/队伍批次）。
            SkillId::S021 => SkillDef {
                id,
                tree: SkillTree::F,
                name: "虔诚",
                needs_point: false,
                effect: W098bNova { kind: W098bNovaKind::Devotion, radius: Fix64::from_num(250.0), kb_ji: Fix64::ONE },
                growth: SkillGrowth {
                    windup_base: 0.7,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    ..DEF_ZERO
                },
            },
            // S023 电弧（098b 名册的 D 栏技能）——**098c 无此技能**（war3map_pretty.j 全库 `S023` 出现 0 次）。
            // 2026-09-12 审计：从学习树移除并停用（不可学习/不可施放），仅保留占位以维持 id 映射稳定。
            // 原实现（直行弹 6.375+0.75L、CD 16→10）系 098b 交接内容，不属 098c 复刻范围。
            SkillId::S023 => SkillDef {
                id,
                tree: SkillTree::D,
                name: "电弧（非 098c·未实装）",
                needs_point: false,
                effect: Unimplemented,
                growth: SkillGrowth { ..DEF_ZERO },
            },
            // ===== 未实装名册（显式占位：UI 可见「未实装」标注，不误认为漏做） =====
            // S022 镜像分身（C 栏，文档 C 树；CE 1.10B S048 同名技能，098c 不含）：
            // 制造 2 个非实体镜像，跟随施法者、周期施放火球；施法者 +25 移速、期间免疫锁链与减益。
            // 火球伤害 1/1.5/2/2.5/3/3.5 → growth.damage_base 1.0、delta 0.5；CD 19/17/15/13/11/9
            // → cooldown_base 19、delta -2；duration 4 恒定。
            SkillId::S022 => SkillDef {
                id,
                tree: SkillTree::C,
                name: "镜像分身",
                needs_point: false,
                effect: Mirror {
                    count: 2,
                    duration: Fix64::from_num(4.0),
                    speed_bonus: Fix64::from_num(25.0 / 210.0), // +25 移速（倍率约定：1 + 25/210）
                    fire_interval: Fix64::from_num(1.0),         // 分身每 1s 射一发火球
                    clone_offset: Fix64::from_num(60.0),         // 分身相对施法者的左右偏移
                },
                growth: SkillGrowth {
                    cooldown_base: 19.0,
                    cooldown_delta: -2.0,
                    duration_base: 4.0,
                    damage_base: 1.0,
                    damage_delta: 0.5,
                    ..DEF_ZERO
                },
            },
            SkillId::S024 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "物品（未实装）",
                needs_point: false,
                effect: Unimplemented,
                growth: SkillGrowth { ..DEF_ZERO },
            },
            SkillId::S030 => SkillDef {
                id,
                tree: SkillTree::F,
                name: "怀表（未实装：沉默缩短）",
                needs_point: false,
                effect: Unimplemented,
                growth: SkillGrowth { ..DEF_ZERO },
            },
            SkillId::S031 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "锁链附加（未实装）",
                needs_point: false,
                effect: Unimplemented,
                growth: SkillGrowth { ..DEF_ZERO },
            },
            SkillId::S032 | SkillId::S033 | SkillId::S034 | SkillId::S035 | SkillId::S036 => SkillDef {
                id,
                tree: SkillTree::G,
                name: "切换键（未实装）",
                needs_point: false,
                effect: Unimplemented,
                growth: SkillGrowth { ..DEF_ZERO },
            },
            _ => return None,
        };
        Some(def)
    }

    /// 形态 B 定义（E 槽 + T 槽；其余槽位随 B4 后续批次）。
    fn warlock098b_def_alt(id: SkillId) -> Option<SkillDef> {
        use SkillEffect::*;
        let def = match id {
            // S008B 岩浆（098c OB）：400/s 滚石 4*jn 秒，持续推撞+肉饼减速、吸收弹体，
            // 寿命尽爆炸 3+1.5L（EB L5744）；CD 与陨石共用。
            SkillId::S008 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "岩浆",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Magma,
                    speed: Fix64::from_num(400.0),
                    radius: Fix64::from_num(72.0),
                    life: Fix64::from_num(2.0), // 098c OB: ev=2*(1+.1ei)
                    // 098c `EB` 爆炸：`tI(nr,cX,.6,...)`（11798）。撞柱另有 `mI(...,.8)`（11784，未建模）。
                    kb_ji: Fix64::from_num(0.6),
                    ignite: None,
                    // w3a `aare` B 段 = 70（岩浆 AoE）；但本作爆炸结算半径与 aare 语义未完全对应
                    //（待核），暂保留 200 以维持现有手感与测试。
                    blast: Some(Fix64::from_num(200.0)),
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Magma）：Max AoE 伤害 4.5→15、CD 20→16.5（均 8 级）。
                    // max_level=8，delta 取原斜率：伤害 1.5/级、CD 0.5/级。
                    cooldown_base: 20.0,
                    cooldown_delta: -0.5,    // 098c: 20->16.5 (8 lv)
                    damage_base: 4.5,
                    damage_delta: 1.5,       // 098c: 4.5->15 (8 lv)
                    duration_base: 4.0,
                    ..DEF_ZERO
                },
            },
            // S009B 分裂弹·区域（098c GB Da=true）：280/s 半径 50 大弹，飞行中持续螺旋撒侧弹。
            SkillId::S009 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "分裂弹·区域",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(280.0),
                    radius: Fix64::from_num(50.0),
                    life: Fix64::from_num(2.2),
                    kb_ji: Fix64::from_num(1.4),
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt 分裂弹·区域 orb，8 档）：每弹伤害 3.0→6.5、CD 30→20。
                    // 与 A 形态（splitter "splits into minor missiles"）端点完全相同。
                    // max_level=8，delta 取原斜率：伤害 0.5/级、CD 逐档表。
                    cooldown_base: 30.0,
                    cooldown_delta: -1.4286, // 098c: 30->20 (8 lv, original slope)
                    cooldown_levels: Some(&[30.0, 27.0, 25.0, 24.0, 23.0, 22.0, 21.0, 20.0]), // 098c 逐档
                    damage_base: 3.0,
                    damage_delta: 0.5,       // 098c: 3.0->6.5 (8 lv)
                    extra_base: 2.5,
                    extra_delta: 0.5,
                    ..DEF_ZERO
                },
            },
            // S010B 疾风步·隐身（098c IB）：+100 速 4s 隐身（无接触吸血，对齐 098c）。
            SkillId::S010 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "疾风步·隐身",
                needs_point: false,
                effect: W098bUtility {
                    kind: W098bUtilKind::Windwalk,
                    // 098c `IB`：`gR(ii,hR(ii)+Dr/2)`，`Dr=$C8=200` → **平加** +100。
                    speed: Fix64::from_num(100.0),
                    max_distance: Fix64::ZERO,
                },
                growth: SkillGrowth {
                    // 形态 B（潜行/隐身）**冷却与 A 共用**（098c IB）→ base 30、逐档同 A（max_level=8）。
                    // 持续：098c 调试输出 S010 两模式分别为「Wind Walk (charge) 3.1*jn」与
                    // 「Wind Walk (invisibility) 4*jn」→ **B 形态取 4.0**（勿套用 A 形态的 3.1）。
                    cooldown_base: 30.0,
                    cooldown_delta: -1.857, // 098c: 30->17 (8 lv, shared with A)
                    // w3a `acdn` B 级实证：与 A 形态完全同一条冷却曲线（不是线性斜率）。
                    cooldown_levels: Some(&[30.0, 26.0, 23.0, 21.0, 20.0, 19.0, 18.0, 17.0]),
                    duration_base: 4.0,
                    ..DEF_ZERO
                },
            },
            // S014B 汲取·削弱（098c `oc` 13048）——900/s、半径 35、`xv=1`；命中目标输出 ×0.5 持续 (6+1.5L)×jn。
            // 寿命：**首段 `(1+.1ei)×.12` 秒**（≈108 距离），到期 `Gv=pi=ic`(13242) 置 `bv/Nv=true` 并续 `(1+.1ei)` 秒，
            // 次段到期销毁；期间命中友军（含自己）→ `Gn×1.1` + 转向最近敌人（见 world.rs `weaken_armed`）。
            // `life` 仅作**无点目标时的回退**。
            SkillId::S014 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "汲取·削弱",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(900.0),
                    radius: Fix64::from_num(35.0),
                    life: Fix64::from_num(0.12),
                    kb_ji: Fix64::from_num(0.6), // 098c `mI(nr,Vr,ZO,.6)`（13132）→ 60% 击退
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Weaken,
                },
                growth: SkillGrowth {
                    // 098c `oc`：伤害 `ZO=4+Xv` = **4+L → 5…12**（tooltip 的 5→11 已过时，按代码）；
                    // 持续 `(6+1.5Xv)` = 7.5→18；CD 22→18.5（均 8 级）。
                    cooldown_base: 22.0,
                    cooldown_delta: -0.5,    // 098c: 22->18.5 (8 lv)
                    damage_base: 5.0,
                    damage_delta: 1.0,       // 098c 代码: 4+L → L1=5 … L8=12
                    duration_base: 7.5,
                    duration_delta: 1.5,     // 098c: 7.5->18 (8 lv)
                    ..DEF_ZERO
                },
            },
            // S015B 火焰喷射·簇射（098c `Ac` 簇射支）：一次 5 发、步长 **5.5°**（`Er=-2..2` → ±11°，
            // 总张角 22°）、800/s、单发 3+0.4L。
            SkillId::S015 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "火焰喷射·簇射",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(800.0),
                    radius: Fix64::from_num(22.0),
                    life: Fix64::from_num(0.89),
                    kb_ji: Fix64::from_num(0.65),
                    ignite: None,
                    blast: None,
                    count: 5,
                    // 098c `Ac`：`Xr = 5.5*bj_DEGTORAD*Er`，`Er` 从 -2 到 2 → 每道相对中心 **5.5°**（总 ±11°）。
                    spread_step: 5.5_f64.to_radians(),
                    on_hit: W098bOnHit::Ki,
                },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt 簇射 "Fires 5 missiles at once"，8 档）：
                    // 单发 3.0→5.8（+0.4/级）、CD 14→7。
                    // ⚠ 勿用 A 形态 Fire Spray（流射）的 2.6→4.0 / 16→9，那是另一技能。
                    // max_level=8，delta 取原斜率：伤害 0.4/级、CD 1.0/级。
                    cooldown_base: 14.0,
                    cooldown_delta: -1.0,    // 098c: 14->7 (8 lv)
                    damage_base: 3.0,
                    damage_delta: 0.4,       // 098c: 3.0->5.8 (8 lv)
                    ..DEF_ZERO
                },
            },
            // S012B 冲撞·凤凰（098c WB）：3.1×jn 可操向冲刺——点地转向，施法只给冲量；凤凰弹伤害 4+0.5×(R+E)。
            // CD 同 098c Thrust B 形态 17.5→8.0（9 级逐档）；无射程 clamp（098c WB 不限制点地距离）。
            SkillId::S012 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "冲撞·凤凰",
                needs_point: true,
                effect: W098bUtility { kind: W098bUtilKind::Phoenix, speed: Fix64::from_num(667.0), max_distance: Fix64::from_num(770.0) },
                growth: SkillGrowth {
                    cooldown_base: 17.5,
                    cooldown_delta: -1.1875, // 098c: 17.5->8.0 (9 lv, w3a B 段)
                    cooldown_levels: Some(&[17.5, 15.0, 13.0, 11.5, 10.0, 9.5, 9.0, 8.5, 8.0]), // w3a acdn B 段
                    max_distance_base: 770.0,
                    max_distance_delta: 55.0,
                    damage_base: 4.0,
                    damage_delta: 0.5,
                    duration_base: 3.1,
                    ..DEF_ZERO
                },
            },
            // S013B 移形换位·搬运（098c pB）：800/s 弹到哪人被带到哪（600×(1+.1ei)）→ 搬运瞬移 600。
            SkillId::S013 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "移形换位·搬运",
                needs_point: true,
                effect: Warlock098b {
                    // 098c `pB`：弹体速度 800、半径 40、射程 600×(1+.1ei)；到达后把施法者传送过去。
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(800.0),
                    radius: Fix64::from_num(40.0),
                    life: Fix64::from_num(600.0 / 800.0),
                    kb_ji: Fix64::ZERO,
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::CarrySelf,
                },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt 搬运 "Cast a bolt that will transfer you to its location"，8 档）：
                    // CD 14→4。max_level=8，delta 取原斜率（1.4286/级）。
                    // 射程：该 tooltip **无射程字段** → 维持 098b 文档口径 600（600×(1+.1ei)）。
                    // （"Teleports ... Range: 900 / cd 17.5→8.5" 是 R 槽**另一个**技能，非搬运。）
                    cooldown_base: 14.0,
                    cooldown_delta: -1.4286, // 098c: 14->4 (8 lv)
                    cooldown_levels: Some(&[14.0, 11.5, 9.5, 8.0, 7.0, 6.0, 5.0, 4.0]), // w3a acdn B 段
                    max_distance_base: 600.0,
                    ..DEF_ZERO
                },
            },
            // S017B 禁锢·沉默（098c `CC`/`cC`/`BC`）：从施法者**后方 210** 生成**两枚**双生弹
            //（方向 = 瞄准 ±**0.3 rad**）、speed 900、半径 23、`Av[+1]=false Av[+2]=true Av[+3]=false`
            //（**只与其他弹体碰**）；任一到期 → 双弹间**连线沉默**（垂距 <100、落在线段内）。
            // **无任何直接伤害**。`life = ((min(Rr,900(1+.1ei))+210)/900)*1.04675`（spawn 时按距离算）。
            // 双生弹的生成/连线由 world.rs 特判（count/spread 走专用分支）。
            SkillId::S017 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "禁锢·沉默",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(900.0),
                    radius: Fix64::from_num(23.0),
                    life: Fix64::from_num(1.29), // spawn 时按 `((min(Rr,900(1+.1ei))+210)/900)*1.04675` 覆盖
                    kb_ji: Fix64::ZERO,
                    ignite: None,
                    blast: None,
                    count: 2, // 双生弹（专用分支生成）
                    spread_step: 0.3,
                    on_hit: W098bOnHit::TwinSilence,
                },
                growth: SkillGrowth {
                    // 098c（w3a_strings.txt Disable=silence）：CD 16→12.5（8 级），delta 取原斜率 0.5/级。
                    cooldown_base: 16.0,
                    cooldown_delta: -0.5, // 098c: 16->12.5 (8 lv)
                    cooldown_levels: Some(&[16.0, 15.5, 15.0, 14.5, 14.0, 13.5, 13.0, 12.5]), // w3a acdn B 段
                    duration_base: 5.0, // 线段沉默时长（近似 098c `AC` 的基础 5s）
                    ..DEF_ZERO
                },
            },
            // S018B 引力·力场（098c Mc/Lc）：850/s 飞到落点生成静立场：伤敌/奶队友（StarZone）。
            SkillId::S018 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "引力·力场",
                needs_point: true,
                effect: StarZone {
                    damage_per_sec: Fix64::ZERO, // stats（逐级 2.25→8.0）取 growth
                    heal_per_sec: Fix64::ZERO,   // stats.extra（1.0+0.2L）取 growth
                    // 基线半径 175（098c `Rv=250×.7√(1+.1×范围精通)`；x=0 时 =175），
                    // 实际施法时按施法者范围精通缩放（见 world.rs StarZone）。
                    radius: Fix64::from_num(175.0),
                    duration: 5.0,
                    range: Fix64::from_num(850.0),
                },
                growth: SkillGrowth {
                    cooldown_base: 26.0,
                    // 力场每秒伤害（098c `kc` 减益 659 + `yO`/`oR`）：`yO` 存 `de=(ZO/OX)*.25`、
                    // `oR` 每 **0.25s** 结算 `de` ⇒ **DPS = ZO/OX = (.2+.25*Yr)/.2 = 1+1.25*Yr**（Yr=等级）。
                    // **线性**（tooltip 的 2.25→8.00“非线性”表已过时，以代码为准）。
                    damage_base: 2.25,
                    damage_delta: 1.25,
                    damage_levels: Some(&[2.25, 3.50, 4.75, 6.00, 7.25, 8.50, 9.75, 11.00]),
                    // 每秒生命恢复（098c `kc` 同队 `PX(Vr, .13+.03*Yr)`，每 0.18s 脉冲）
                    // ⇒ 奶/s = `(.13+.03*Yr)/.18` = `(13+3*L)/18`（L1=8/9，+1/6 每级）。
                    extra_base: 8.0 / 9.0,
                    extra_delta: 1.0 / 6.0,
                    // 基线半径 175（098c `Rv=250×.7√(1+.1×范围精通)`，见 world.rs 施法缩放）。
                    radius_base: 175.0,
                    duration_base: 5.0,
                    range_base: 850.0,    // 098c Mc: range 850*(1+.1ei)
                    speed_base: 850.0,
                    ..DEF_ZERO
                },
            },
            // S019B 锁链·红链（Induction）：把施法者拉向**敌人**（raw DA 4298，无 YI）；命中队友/柱子时
            // 改为 `YI` 沿线切割 + `sc`(raw 7240-7266) 的 +100 移速 4s / `S031→2` / `4.5×jn` 断链。
            // 闪电值走 growth.extra（1.0→3.4，+0.3/级），见 world.rs。
            SkillId::S019 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "锁链·红链",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(900.0), // 098c Uc: speed 900
                    radius: Fix64::from_num(35.0),
                    life: Fix64::from_num(2.0),
                    kb_ji: Fix64::ONE,
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::RedChain,
                },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt Induction）：CD 16 恒定、伤害 0.2→1.8（9 级）。
                    // max_level=9，delta 取原斜率：CD 恒定 16、伤害 0.2/级。
                    cooldown_base: 16.0,
                    cooldown_delta: 0.0,
                    // 伤害：同 A，098c 在 `if je` 内每 0.18s 一次 `0.2×Yr`，存每秒 DPS。
                    damage_base: 0.2 / 0.18,
                    damage_delta: 0.2 / 0.18, // 098c: 每 tick 0.2->1.8 (9 lv) ÷ 0.18
                    duration_base: 0.5,
                    // 098c 红链闪电（目标为友军/柱子时引发）：1.0→3.4（9 级），delta 取原斜率 0.3/级。
                    // world.rs 读 stats.extra 作为闪电伤害。
                    extra_base: 1.0,
                    extra_delta: 0.3,       // 098c: lightning 1.0->3.4 (9 lv)
                    ..DEF_ZERO
                },
            },
            // S016B 弹跳弹·充能（098c `dc`/`cc`）：900/s 固定射程；命中生成魂→回飞→距 64 内清 CD。
            SkillId::S016 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "弹跳弹·充能",
                needs_point: true,
                effect: Warlock098b {
                    proj: W098bProjKind::Straight,
                    speed: Fix64::from_num(900.0),
                    radius: Fix64::from_num(35.0),
                    life: Fix64::from_num(1.0),
                    kb_ji: Fix64::from_num(1.15), // 098c `dc`：`mI(nr,Vr,gv*(5.1+.9*Xv),1.15)`
                    ignite: None,
                    blast: None,
                    count: 1,
                    spread_step: 0.0,
                    on_hit: W098bOnHit::Recharge,
                },
                growth: SkillGrowth {
                    // 098c 校准（w3a_strings.txt 充能 "Cast a missile that will return to you if you hit"，8 档）：
                    // 伤害 6→12.3（+0.9/级）、CD 23.5→18.5、射程恒定 900。
                    // ⚠ 勿用 A 形态 Bouncer（弹跳弹）的 6→13 / 20→13，那是另一技能。
                    // max_level=8，delta 取原斜率：伤害 0.9/级、CD 0.7143/级。
                    cooldown_base: 23.5,
                    cooldown_delta: -0.7143, // 098c: 23.5->18.5 (8 lv)
                    cooldown_levels: Some(&[23.5, 22.0, 21.0, 20.5, 20.0, 19.5, 19.0, 18.5]), // w3a acdn B 段
                    damage_base: 6.0,
                    damage_delta: 0.9,       // 098c: 6->12.3 (8 lv)
                    ..DEF_ZERO
                },
            },
            // S011B 瞬间移动·镜像（098c S034 树的 B 形态，**可达**）：
            // JASS 中 S011 只调 `HB()`，**没有 `Fa` 形态分支** → 效果与 A 完全相同
            //（范围同样 `700+70×Wr`）；B 形态唯一的差别是**引擎冷却表**（w3a `acdn` B 段）。
            // 注：该形态 tooltip 写 `Range: 900`（固定），与 JASS 的 `700+70×Wr` 冲突 —— 按
            //「JASS 为准」取后者，tooltip 判为 098c 自身的文案不一致。
            SkillId::S011 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "瞬间移动·镜像",
                needs_point: true,
                effect: W098bUtility { kind: W098bUtilKind::Blink, speed: Fix64::ZERO, max_distance: Fix64::from_num(770.0) },
                growth: SkillGrowth {
                    cooldown_base: 17.5,
                    cooldown_delta: -1.375, // 098c: 17.5->6.5 (9 lv)
                    cooldown_levels: Some(&[17.5, 15.0, 13.0, 11.5, 10.5, 9.5, 8.5, 7.5, 6.5]), // w3a acdn B 段
                    max_distance_base: 770.0,
                    max_distance_delta: 70.0,
                    ..DEF_ZERO
                },
            },
            _ => return None,
        };
        Some(def)
    }

    /// 旧（Unity demo）尺度的原始定义表；仅被 [`Self::def`] 的过渡缩放消费。
    fn raw_def(id: SkillId) -> SkillDef {
        use SkillEffect::*;
        // 已实现技能：给出真实数值（参考原版）。
        // 其余技能：暂以 Unimplemented 占位（契约存在，可绑定/学习，但暂不落地效果）。
        match id {
            SkillId::Boost => SkillDef {
                id,
                tree: SkillTree::C,
                name: "疾跑",
                needs_point: false,
                effect: Boost { duration: Fix64::from_num(5.0) },
                growth: SkillGrowth { recovery_base: 0.2, cooldown_base: 10.0, duration_base: 5.0, ..DEF_ZERO },
            },
            SkillId::Shield => SkillDef {
                id,
                tree: SkillTree::C,
                name: "护盾",
                needs_point: false,
                effect: ReflectShield { duration: Fix64::from_num(2.0) },
                growth: SkillGrowth { recovery_base: 0.1, cooldown_base: 5.0, duration_base: 2.0, ..DEF_ZERO },
            },
            SkillId::Shadow => SkillDef {
                id,
                tree: SkillTree::C,
                name: "影身",
                needs_point: false,
                effect: Shadow,
                growth: SkillGrowth { recovery_base: 0.1, cooldown_base: 3.0, duration_base: 2.5, ..DEF_ZERO }, // duration = 记号有效窗口
            },
            SkillId::Fake => SkillDef {
                id,
                tree: SkillTree::C,
                name: "幻象",
                needs_point: false,
                effect: FakeSetup { max_time: Fix64::from_num(3.0) },
                growth: SkillGrowth { recovery_base: 0.1, cooldown_base: 5.0, duration_base: 3.0, ..DEF_ZERO },
            },
            SkillId::Blink => SkillDef {
                id,
                tree: SkillTree::R,
                name: "闪烁",
                needs_point: true,
                effect: Blink { max_distance: Fix64::from_num(6.0) },
                growth: SkillGrowth { cooldown_base: 3.0, max_distance_base: 6.0, ..DEF_ZERO },
            },
            SkillId::DashStrike => SkillDef {
                id,
                tree: SkillTree::R,
                name: "冲锋",
                needs_point: true,
                effect: DashStrike {
                    speed: Fix64::from_num(8.0),
                    duration: Fix64::from_num(0.5),
                    push_power: Fix64::from_num(6.0),
                    push_time: Fix64::from_num(0.6),
                    push_damage: Fix64::from_num(8.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.15,
                    cooldown_base: 3.0,
                    duration_base: 0.5,
                    speed_base: 8.0,
                    push_power_base: 6.0,
                    push_power_delta: 1.0,
                    push_time_base: 0.6,
                    push_damage_base: 8.0,
                    push_damage_delta: 2.0,
                    ..DEF_ZERO
                },
            },
            SkillId::Blink2 => SkillDef {
                id,
                tree: SkillTree::R,
                name: "二段闪",
                needs_point: true,
                effect: Blink2 { max_distance: Fix64::from_num(5.0) },
                growth: SkillGrowth { cooldown_base: 6.0, max_distance_base: 5.0, duration_base: 2.0, ..DEF_ZERO }, // duration = 二段可用窗口
            },
            SkillId::DashSlash => SkillDef {
                id,
                tree: SkillTree::R,
                name: "冲刺斩",
                needs_point: true,
                effect: DashSlash { speed: Fix64::from_num(15.0) },
                growth: SkillGrowth { windup_base: 0.1, recovery_base: 0.1, cooldown_base: 5.0, speed_base: 15.0, ..DEF_ZERO },
            },
            SkillId::BlinkToWall => SkillDef {
                id,
                tree: SkillTree::R,
                name: "闪到墙",
                needs_point: true,
                effect: BlinkToWall { max_distance: Fix64::from_num(6.0) },
                growth: SkillGrowth { cooldown_base: 3.0, max_distance_base: 6.0, ..DEF_ZERO },
            },
            SkillId::Rock => SkillDef {
                id,
                tree: SkillTree::E,
                name: "掷石",
                needs_point: true,
                effect: Rock {
                    max_distance: Fix64::from_num(5.0),
                    fuse: Fix64::from_num(0.7),
                    radius: Fix64::from_num(2.0),
                    damage: Fix64::from_num(10.0),
                    bomb_force: Fix64::from_num(8.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.2,
                    recovery_base: 0.2,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    damage_delta: 2.0,
                    radius_base: 2.0,
                    duration_base: 0.7,
                    max_distance_base: 5.0,
                    ..DEF_ZERO
                },
            },
            SkillId::StealthPush => SkillDef {
                id,
                tree: SkillTree::E,
                name: "潜行踢",
                needs_point: false,
                effect: StealthPush {
                    duration: Fix64::from_num(2.0),
                    push_power: Fix64::from_num(4.0),
                    push_time: Fix64::from_num(0.5),
                    push_damage: Fix64::from_num(5.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.25,
                    recovery_base: 0.15,
                    cooldown_base: 5.0,
                    push_damage_base: 5.0,
                    push_damage_delta: 1.5,
                    ..DEF_ZERO
                },
            },
            // E 树：掷弹 = 滚动火球（持续接触 DoT）；火球（D 树）用 Bullet。
            SkillId::StoneShot => SkillDef {
                id,
                tree: SkillTree::E,
                name: "掷弹",
                needs_point: true,
                effect: RollProjectile {
                    speed: Fix64::from_num(6.0),
                    damage_per_sec: Fix64::from_num(2.0),
                    radius: Fix64::from_num(0.7),
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.15,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    cooldown_delta: -0.2,
                    damage_base: 2.0,
                    damage_delta: 0.5,
                    speed_base: 6.0,
                    range_base: 12.0,
                    radius_base: 0.7,
                    max_distance_delta: 1.0,
                    ..DEF_ZERO
                },
            },
            // E 树：潜行踢·连推（撞障碍后重新触发）。
            SkillId::StealthPush2 => SkillDef {
                id,
                tree: SkillTree::E,
                name: "潜行踢·连推",
                needs_point: false,
                effect: StealthPush2 {
                    duration: Fix64::from_num(2.0),
                    push_power: Fix64::from_num(4.0),
                    push_time: Fix64::from_num(0.5),
                    push_damage: Fix64::from_num(5.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.25,
                    recovery_base: 0.15,
                    cooldown_base: 5.0,
                    push_damage_base: 5.0,
                    push_damage_delta: 1.5,
                    ..DEF_ZERO
                },
            },
            // E 树：撒弹线（E3 = 到终点爆散射击）。
            SkillId::LineBeam => SkillDef {
                id,
                tree: SkillTree::E,
                name: "撒弹线",
                needs_point: true,
                effect: ScatterBurst {
                    speed: Fix64::from_num(6.0),
                    range: Fix64::from_num(8.0),
                    count: 8,
                    step_rad: std::f64::consts::FRAC_PI_4 * 0.11, // 8 发小步进
                    bullet_speed: Fix64::from_num(6.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 6.0,
                    cooldown_delta: -0.3,
                    range_base: 8.0,
                    speed_base: 6.0,
                    ..DEF_ZERO
                },
            },
            // E 树：撒弹线·E3b（沿途周期性散射击）。
            SkillId::LineExplode => SkillDef {
                id,
                tree: SkillTree::E,
                name: "散射弹线",
                needs_point: true,
                effect: ScatterPeriodic {
                    speed: Fix64::from_num(6.0),
                    range: Fix64::from_num(8.0),
                    count: 10,
                    interval: 0.2,
                    bullet_speed: Fix64::from_num(6.0),
                    turn_rad: 0.1,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 6.0,
                    cooldown_delta: -0.3,
                    range_base: 8.0,
                    speed_base: 6.0,
                    ..DEF_ZERO
                },
            },
            // D 树：回旋镖火球（D2）
            SkillId::D2Fireball => SkillDef {
                id,
                tree: SkillTree::D,
                name: "回旋镖",
                needs_point: true,
                effect: Boomerang {
                    speed: Fix64::from_num(8.0),
                    accelerate: Fix64::from_num(0.2),
                    radius: Fix64::from_num(1.0),
                    damage: Fix64::from_num(12.0),
                    push_power: Fix64::from_num(8.0),
                    push_time: Fix64::from_num(1.0),
                    life: Fix64::from_num(3.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.12,
                    recovery_base: 0.1,
                    cooldown_base: 2.5,
                    cooldown_delta: -0.2,
                    damage_base: 12.0,
                    damage_delta: 3.0,
                    speed_base: 8.0,
                    push_power_base: 8.0,
                    radius_base: 1.0,
                    push_time_base: 1.0,
                    duration_base: 3.0,
                    ..DEF_ZERO
                },
            },
            // D 树：追踪导弹（锁定点击处最近）
            SkillId::D3Missile => SkillDef {
                id,
                tree: SkillTree::D,
                name: "导弹",
                needs_point: true,
                effect: Missile {
                    speed: Fix64::from_num(7.0),
                    radius: Fix64::from_num(1.6),
                    damage: Fix64::from_num(18.0),
                    push_power: Fix64::from_num(9.0),
                    push_time: Fix64::from_num(1.0),
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.2,
                    recovery_base: 0.15,
                    cooldown_base: 4.0,
                    cooldown_delta: -0.3,
                    damage_base: 18.0,
                    damage_delta: 4.0,
                    radius_base: 1.6,
                    radius_delta: 0.1,
                    speed_base: 7.0,
                    push_power_base: 9.0,
                    push_time_base: 1.0,
                    range_base: 12.0,
                    ..DEF_ZERO
                },
            },
            // D 树：双香蕉曲线弹（D4）
            SkillId::D4Fireball => SkillDef {
                id,
                tree: SkillTree::D,
                name: "香蕉弹",
                needs_point: true,
                effect: Banana {
                    count: 2,
                    turn_rad: std::f64::consts::FRAC_PI_4,
                    speed: Fix64::from_num(8.0),
                    radius: Fix64::from_num(1.0),
                    damage: Fix64::from_num(10.0),
                    push_power: Fix64::from_num(5.0),
                    push_time: Fix64::from_num(1.0),
                    life: Fix64::from_num(2.5),
                },
                growth: SkillGrowth {
                    windup_base: 0.15,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    damage_delta: 2.0,
                    speed_base: 8.0,
                    push_power_base: 5.0,
                    radius_base: 1.0,
                    push_time_base: 1.0,
                    duration_base: 2.5,
                    ..DEF_ZERO
                },
            },
            // T 树：吸血链镖（T1b）
            SkillId::TLeech => SkillDef {
                id,
                tree: SkillTree::T,
                name: "吸血链镖",
                needs_point: true,
                effect: ChainLeech {
                    speed: Fix64::from_num(12.0),
                    damage: Fix64::from_num(5.0),
                    heal: Fix64::from_num(5.0),
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 5.0,
                    damage_delta: 1.0,
                    speed_base: 12.0,
                    ..DEF_ZERO
                },
            },
            // T 树：扇扫连射（T2）
            SkillId::T2Shot => SkillDef {
                id,
                tree: SkillTree::T,
                name: "扇扫连射",
                needs_point: true,
                effect: Sweep {
                    bullet_speed: Fix64::from_num(8.0),
                    damage: Fix64::from_num(8.0),
                    count: 8,
                    cadence: 0.1,
                    turn_step: 0.1,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 4.0,
                    damage_base: 8.0,
                    damage_delta: 1.5,
                    speed_base: 8.0,
                    ..DEF_ZERO
                },
            },
            // T 树：扇面齐射（T2b）
            SkillId::T2Volley => SkillDef {
                id,
                tree: SkillTree::T,
                name: "扇面齐射",
                needs_point: true,
                effect: Volley {
                    bullet_speed: Fix64::from_num(8.0),
                    damage: Fix64::from_num(8.0),
                    count: 4,
                    spread_step: std::f64::consts::FRAC_PI_8,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 8.0,
                    damage_delta: 1.5,
                    speed_base: 8.0,
                    ..DEF_ZERO
                },
            },
            // T 树：跳弹·衰减（T3）
            SkillId::T3Fast => SkillDef {
                id,
                tree: SkillTree::T,
                name: "跳弹",
                needs_point: true,
                effect: JumpDecay {
                    speed: Fix64::from_num(20.0),
                    damage: Fix64::from_num(5.0),
                    range: Fix64::from_num(12.0),
                    ratio_decay: Fix64::from_num(0.2),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 5.0,
                    damage_delta: 1.0,
                    speed_base: 20.0,
                    ..DEF_ZERO
                },
            },
            // T 树：跳弹·蓄力（T3b）
            SkillId::T3Fast2 => SkillDef {
                id,
                tree: SkillTree::T,
                name: "蓄力跳弹",
                needs_point: true,
                effect: BonusChain {
                    speed: Fix64::from_num(15.0),
                    damage: Fix64::from_num(5.0),
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 5.0,
                    damage_delta: 1.0,
                    speed_base: 15.0,
                    range_base: 12.0,
                    ..DEF_ZERO
                },
            },
            // T 树：转镖吸血（TestLeech）
            SkillId::TestLeech => SkillDef {
                id,
                tree: SkillTree::T,
                name: "转镖",
                needs_point: true,
                effect: TurnLeech {
                    speed: Fix64::from_num(6.0),
                    damage: Fix64::from_num(10.0),
                    heal: Fix64::from_num(10.0),
                    turn_delay: Fix64::from_num(0.3), // 先直线飞 0.3s 再转向最近敌人（转镖手感）
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    damage_delta: 2.0,
                    speed_base: 6.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：蓝线回拉（Y1）
            SkillId::Y1BlueLine => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "蓝线回拉",
                needs_point: true,
                effect: Tether {
                    damage: Fix64::from_num(2.0),
                    pull_speed: Fix64::from_num(2.0),
                    duration: Fix64::from_num(2.0),
                    beam: false,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 2.0,
                    damage_delta: 0.4,
                    speed_base: 2.0,
                    duration_base: 2.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：红线回拉+扇伤（Y1b）
            SkillId::Y1BlueLine2 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "红线回拉",
                needs_point: true,
                effect: Tether {
                    damage: Fix64::from_num(2.0),
                    pull_speed: Fix64::from_num(2.0),
                    duration: Fix64::from_num(2.0),
                    beam: true,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 2.0,
                    damage_delta: 0.4,
                    speed_base: 2.0,
                    duration_base: 2.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：撞击迟缓（Y2）
            SkillId::Y2Delay => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "撞击迟缓",
                needs_point: true,
                effect: PushShot {
                    speed: Fix64::from_num(10.0),
                    damage: Fix64::from_num(8.0),
                    push_power: Fix64::from_num(9.0),
                    push_time: Fix64::from_num(2.0),
                    range: Fix64::from_num(12.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 8.0,
                    damage_delta: 1.5,
                    speed_base: 10.0,
                    push_power_base: 9.0,
                    push_time_base: 2.0,
                    range_base: 12.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：束缚线（Y2b）
            SkillId::Y2Suite => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "束缚线",
                needs_point: true,
                effect: BindLine {
                    speed: Fix64::from_num(8.0),
                    count: 2,
                    bind_time: 3.0,
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 6.0,
                    speed_base: 8.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：引力场（Y3）
            SkillId::Y3Zone => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "引力场",
                needs_point: true,
                effect: GravityZone {
                    speed: Fix64::from_num(4.0),
                    pull_speed: Fix64::from_num(2.0),
                    radius: Fix64::from_num(2.5),
                    life: 4.0,
                    range: Fix64::from_num(10.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 4.0,
                    speed_base: 4.0,
                    radius_base: 2.5,
                    duration_base: 4.0,
                    range_base: 10.0,
                    ..DEF_ZERO
                },
            },
            // Y 树：星域持续伤（Y3b）
            SkillId::Y3Zone2 => SkillDef {
                id,
                tree: SkillTree::Y,
                name: "星域",
                needs_point: true,
                effect: StarZone {
                    damage_per_sec: Fix64::from_num(2.0),
                    heal_per_sec: Fix64::from_num(2.0),
                    radius: Fix64::from_num(1.6),
                    duration: 4.0,
                    range: Fix64::from_num(6.0),
                },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 10.0,
                    damage_base: 2.0,
                    damage_delta: 0.3,
                    radius_base: 1.6,
                    duration_base: 4.0,
                    ..DEF_ZERO
                },
            },
            // D 树：雷电（TestLightning）——指向性即时射线，命中敌人伤害+推，撞障碍停止。
            SkillId::TestLightning => SkillDef {
                id,
                tree: SkillTree::D,
                name: "雷电",
                needs_point: true,
                effect: Lightning,
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    damage_base: 10.0,
                    damage_delta: 2.0,
                    range_base: 10.0,
                    push_power_base: 6.0,
                    push_power_delta: 1.0,
                    push_time_base: 1.0,
                    ..DEF_ZERO
                },
            },
            // R 树：换位（TestSwap）——点目标，有敌人则互换位置，否则瞬移过去。
            SkillId::TestSwap => SkillDef {
                id,
                tree: SkillTree::R,
                name: "换位",
                needs_point: true,
                effect: Swap { max_distance: Fix64::from_num(6.0) },
                growth: SkillGrowth {
                    windup_base: 0.1,
                    recovery_base: 0.1,
                    cooldown_base: 3.0,
                    max_distance_base: 6.0,
                    max_distance_delta: 1.0,
                    ..DEF_ZERO
                },
            },
            // —— 其余技能：暂为未实现占位 ——
            skill => SkillDef {
                id,
                tree: skill.tree(),
                name: "未实现",
                needs_point: false,
                effect: Unimplemented,
                growth: DEF_ZERO,
            },
        }
    }
}


// —— 辅助构造 ——
const DEF_ZERO: SkillGrowth = SkillGrowth {
    windup_base: 0.0,
    windup_delta: 0.0,
    recovery_base: 0.1,
    cooldown_base: 1.0,
    cooldown_delta: 0.0,
    damage_base: 0.0,
    damage_delta: 0.0,
    range_base: 0.0,
    radius_base: 0.0,
    radius_delta: 0.0,
    duration_base: 0.0,
    duration_delta: 0.0,
    duration_levels: None,
    speed_base: 0.0,
    push_power_base: 0.0,
    push_power_delta: 0.0,
    push_time_base: 0.0,
    push_damage_base: 0.0,
    push_damage_delta: 0.0,
    max_distance_base: 0.0,
    max_distance_delta: 0.0,
    extra_base: 0.0,
    extra_delta: 0.0,
    cooldown_levels: None,
    damage_levels: None,
};

// 由于 SkillDef 由 DefTable::def 直接构造（非 const，因需运行时 from_num），
// 无需单独的 make 辅助函数。
// NOTE: 技能成长斜率集中在 `SkillGrowth` 表，后续调参只需改这里的数值。

/// 098c 弹体撞柱的**反弹系数 `xv`**（0 = 被挡下）。
/// 依据 JASS 中 `set xv[Nb]=…`：S008（`OB`）=`.75`（衰减反弹），
/// S000/S004/S009/S014/S016/S018 = `1`（满反弹）；其余默认 `-1`→0（被挡）。
pub fn pillar_restitution(id: SkillId) -> Fix64 {
    match id {
        SkillId::S008 => Fix64::from_num(0.75),
        // Only skills whose spawn code does `set xv[Nb]=1`: S004(Ub 11497)/S014A(13306)/S014B(13344)/S016(13742).
        // S000(`Ab`)/S009/S018 never set xv -> default -1 -> destroyed by pillars (JASS-verified).
        SkillId::S004 | SkillId::S014 | SkillId::S016 => Fix64::ONE,
        _ => Fix64::ZERO,
    }
}

/// 098c 弹体撞柱是否**反弹**（`xv > 0`）。
pub fn pillar_bounce_for(id: SkillId) -> bool {
    pillar_restitution(id) > Fix64::ZERO
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 098c `xv` 映射：反弹系数（S008 为 .75 衰减，其余反弹技能 1，未设者 0=被挡）。
    #[test]
    fn pillar_bounce_matches_xv_set() {
        assert_eq!(pillar_restitution(SkillId::S008).to_num::<f64>(), 0.75);
        for id in [SkillId::S004, SkillId::S014, SkillId::S016] {
            assert_eq!(pillar_restitution(id), Fix64::ONE, "{id:?} 应满反弹");
            assert!(pillar_bounce_for(id));
        }
        for id in [SkillId::S000, SkillId::S002, SkillId::S003, SkillId::S009, SkillId::S013, SkillId::S018, SkillId::S019] {
            assert_eq!(pillar_restitution(id), Fix64::ZERO, "{id:?} 未设 xv → 应被柱挡下");
            assert!(!pillar_bounce_for(id));
        }
    }

    /// w3a 逐级冷却交叉校验（真值源：098c `war3map.w3a` 的 `acdn` 与 tooltip「Cooldown」）。
    ///
    /// 由脚本从 w3a 导出，只写入**双方已一致**的项；S007B/S011B（我方未实装 B 形态）除外。
    #[test]
    fn w3a_cooldown_crosscheck() {
        let table: &[(SkillId, bool, &[f64])] = &[
            (SkillId::S000, false, &[4.8, 4.8, 4.8, 4.8, 4.8, 4.8, 4.8, 4.8, 4.8, 4.8]),
            (SkillId::S002, false, &[16.5, 15.5, 15.0, 14.5, 14.0, 13.5, 13.0, 12.5, 12.0]),
            (SkillId::S003, false, &[15.0, 13.5, 12.5, 12.0, 11.5, 11.0, 10.5, 10.0, 9.5]),
            (SkillId::S004, false, &[16.0, 13.9, 12.5, 11.7, 11.0, 10.3, 9.6, 8.9, 8.2]),
            (SkillId::S005, false, &[25.0, 22.5, 20.5, 19.0, 18.0, 17.0, 16.0, 15.0, 14.0]),
            (SkillId::S006, false, &[22.0, 19.5, 17.5, 16.0, 15.0, 14.0, 13.0, 12.0]),
            (SkillId::S007, false, &[21.0, 21.0, 21.0, 21.0, 21.0, 21.0, 21.0, 21.0]),
            (SkillId::S008, false, &[20.0, 19.5, 19.0, 18.5, 18.0, 17.5, 17.0, 16.5]),
            (SkillId::S008, true, &[20.0, 19.5, 19.0, 18.5, 18.0, 17.5, 17.0, 16.5]),
            (SkillId::S009, false, &[30.0, 27.0, 25.0, 24.0, 23.0, 22.0, 21.0, 20.0]),
            (SkillId::S009, true, &[30.0, 27.0, 25.0, 24.0, 23.0, 22.0, 21.0, 20.0]),
            (SkillId::S010, false, &[30.0, 26.0, 23.0, 21.0, 20.0, 19.0, 18.0, 17.0]),
            (SkillId::S010, true, &[30.0, 26.0, 23.0, 21.0, 20.0, 19.0, 18.0, 17.0]),
            (SkillId::S011, false, &[16.0, 13.5, 11.5, 10.0, 9.0, 8.0, 7.0, 6.0, 5.5]),
            (SkillId::S011, true, &[17.5, 15.0, 13.0, 11.5, 10.5, 9.5, 8.5, 7.5, 6.5]),
            (SkillId::S012, false, &[16.5, 14.5, 13.0, 12.0, 11.0, 10.0, 9.0, 8.0, 7.0]),
            (SkillId::S012, true, &[17.5, 15.0, 13.0, 11.5, 10.0, 9.5, 9.0, 8.5, 8.0]),
            (SkillId::S013, false, &[16.0, 13.5, 11.5, 10.0, 9.0, 8.0, 7.0, 6.0]),
            (SkillId::S013, true, &[14.0, 11.5, 9.5, 8.0, 7.0, 6.0, 5.0, 4.0]),
            (SkillId::S014, false, &[22.0, 20.0, 19.0, 18.5, 18.0, 17.5, 17.0, 16.5]),
            (SkillId::S014, true, &[22.0, 21.5, 21.0, 20.5, 20.0, 19.5, 19.0, 18.5]),
            (SkillId::S015, false, &[16.0, 15.0, 14.0, 13.0, 12.0, 11.0, 10.0, 9.0]),
            (SkillId::S015, true, &[14.0, 13.0, 12.0, 11.0, 10.0, 9.0, 8.0, 7.0]),
            (SkillId::S016, false, &[20.0, 19.0, 18.0, 17.0, 16.0, 15.0, 14.0, 13.0]),
            (SkillId::S016, true, &[23.5, 22.0, 21.0, 20.5, 20.0, 19.5, 19.0, 18.5]),
            (SkillId::S017, false, &[25.0, 21.0, 18.0, 16.0, 14.5, 13.0, 11.5, 10.0]),
            (SkillId::S017, true, &[16.0, 15.5, 15.0, 14.5, 14.0, 13.5, 13.0, 12.5]),
            (SkillId::S018, false, &[26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0]),
            (SkillId::S018, true, &[26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0, 26.0]),
            (SkillId::S019, false, &[17.0, 14.5, 12.5, 11.0, 10.0, 9.5, 9.0, 8.5, 8.0]),
            (SkillId::S019, true, &[16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 16.0]),
        ];
        for (id, alt, cds) in table {
            let d = DefTable::def_for(*id, *alt);
            for (i, want) in cds.iter().enumerate() {
                let got = d.stats_at(i as u32 + 1).cooldown.to_num::<f64>();
                assert!(
                    (got - want).abs() < 0.06,
                    "{id:?} alt={alt} L{}: got {got}, want {want} (098c w3a acdn)",
                    i + 1
                );
            }
        }
    }

    /// w3a 逐级持续时间交叉校验（真值源：tooltip「Duration」）。
    #[test]
    fn w3a_duration_crosscheck() {
        let table: &[(SkillId, bool, &[f64])] = &[
            (SkillId::S005, false, &[2.8, 3.0, 3.2, 3.4, 3.6, 3.8, 4.0, 4.2, 4.2]),
            (SkillId::S010, false, &[3.1, 3.1, 3.1, 3.1, 3.1, 3.1, 3.1, 3.1]),
            (SkillId::S010, true, &[4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0]),
            (SkillId::S012, true, &[3.1, 3.1, 3.1, 3.1, 3.1, 3.1, 3.1, 3.1, 3.1]),
            (SkillId::S014, false, &[4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]),
            // S017：098c `yc` 代码 = `4+.25*abilityLevel` → 4.25…6.0（tooltip 4.5…6.25 已过时，按代码）。
            (SkillId::S017, false, &[4.25, 4.5, 4.75, 5.0, 5.25, 5.5, 5.75, 6.0]),
            (SkillId::S006, false, &[3.6, 3.6, 3.6, 3.6, 3.6, 3.6, 3.6, 3.6]),
            (SkillId::S007, false, &[7.0, 7.8, 8.6, 9.4, 10.2, 11.0, 11.8, 12.6]),
            (SkillId::S018, true, &[5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0]),
        ];
        for (id, alt, ds) in table {
            let d = DefTable::def_for(*id, *alt);
            for (i, want) in ds.iter().enumerate() {
                let got = d.stats_at(i as u32 + 1).duration.to_num::<f64>();
                assert!(
                    (got - want).abs() < 0.06,
                    "{id:?} alt={alt} L{}: got {got}, want {want} (098c w3a duration)",
                    i + 1
                );
            }
        }
    }

    /// w3a 逐级**射程**交叉校验（tooltip「Range」，098c w3a）。
    #[test]
    fn w3a_range_crosscheck() {
        let table: &[(SkillId, bool, &[f64])] = &[
            (SkillId::S011, false, &[770.0, 840.0, 910.0, 980.0, 1050.0, 1120.0, 1190.0, 1260.0, 1330.0]),
            (SkillId::S012, false, &[700.0, 750.0, 800.0, 850.0, 900.0, 950.0, 1000.0, 1050.0, 1100.0]),
        ];
        for (id, alt, rs) in table {
            let d = DefTable::def_for(*id, *alt);
            for (i, want) in rs.iter().enumerate() {
                let got = d.stats_at(i as u32 + 1).max_distance.to_num::<f64>();
                assert!(
                    (got - want).abs() < 0.5,
                    "{id:?} alt={alt} L{}: got {got}, want {want} (098c w3a Range)",
                    i + 1
                );
            }
        }
    }



    /// w3a 逐级**单发伤害**交叉校验（数值取自 `war3map.w3a` `aub1` tooltip 的 `Damage:`）。
    ///
    /// 仅收录 tooltip 的 `Damage:` 即**实际命中/单发伤害**的技能：
    /// - S008 陨石 tooltip 是**最大距离**伤害（= 中心值×½，JASS `Zb` 距离衰减），故不在此表（见 `s008_meteor_matches_spec`）。
    /// - S018/S019 的 tooltip 是**每跳**伤害，工程实现按 `/0.18` 存每秒值，单位不同，另见各自 `s01x_*` 测试。
    #[test]
    fn w3a_damage_crosscheck() {
        let table: &[(SkillId, bool, &[f64])] = &[
            (SkillId::S000, false, &[7.0, 7.7, 8.4, 9.1, 9.8, 10.5, 11.2, 11.9, 12.6, 13.3]),
            (SkillId::S002, false, &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0]),
            (SkillId::S003, false, &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0]),
            (SkillId::S004, false, &[7.2, 8.0, 8.8, 9.6, 10.4, 11.2, 12.0]),
            (SkillId::S010, false, &[5.4, 6.2, 7.0, 7.8, 8.6, 9.4]),
            (SkillId::S012, false, &[5.4, 5.8, 6.2, 6.6, 7.0, 7.4, 7.8]),
            (SkillId::S015, false, &[2.6, 2.8, 3.0, 3.2, 3.4, 3.6]),
            // S008 陨石：tooltip「Damage: 7-14」的**上限 = 中心伤害**（`Zb`=12+2L → L1=14）。
            (SkillId::S008, false, &[14.0, 16.0, 18.0, 20.0, 22.0, 24.0, 26.0, 28.0]),
            // S009 分裂弹：tooltip「Damage per missile」（碎片/子弹出伤，等价我们的 `gx`）。
            (SkillId::S009, false, &[3.0, 3.5, 4.0, 4.5, 5.0, 5.5, 6.0, 6.5]),
            // S018B 力场：DPS = `1+1.25*L`（098c `kc`/`yO`/`oR` 代码真值）。
            // 注：w3a tooltip 写「2.25,3.50,4.25,…,8.00（非线性）」，与代码冲突 → 按代码。
            (SkillId::S018, true, &[2.25, 3.50, 4.75, 6.00, 7.25, 8.50, 9.75, 11.00]),
        ];
        for (id, alt, ds) in table {
            let d = DefTable::def_for(*id, *alt);
            for (i, want) in ds.iter().enumerate() {
                let got = d.stats_at(i as u32 + 1).damage.to_num::<f64>();
                assert!(
                    (got - want).abs() < 0.06,
                    "{id:?} alt={alt} L{}: got {got}, want {want} (098c w3a tooltip Damage)",
                    i + 1
                );
            }
        }
    }

    /// 098c 部分技能的 tooltip 伤害是**每跳**值，工程侧存每秒 DPS（÷`je` 门控周期 0.18s）——反算校验。
    #[test]
    fn w3a_per_tick_damage_crosscheck() {
        let table: &[(SkillId, bool, &[f64])] = &[
            // S018A 黑洞：每 tick `0.1+0.2L`（tooltip L1=0.3 → L8=1.7）。
            (SkillId::S018, false, &[0.3, 0.5, 0.7, 0.9, 1.1, 1.3, 1.5, 1.7]),
            // S019A 锁链：每 tick `0.2×L`（tooltip L1=0.2 → L9=1.8）。
            (SkillId::S019, false, &[0.2, 0.4, 0.6, 0.8, 1.0, 1.2, 1.4, 1.6, 1.8]),
        ];
        for (id, alt, ds) in table {
            let d = DefTable::def_for(*id, *alt);
            for (i, want) in ds.iter().enumerate() {
                let per_tick = d.stats_at(i as u32 + 1).damage.to_num::<f64>() * 0.18;
                assert!(
                    (per_tick - want).abs() < 0.03,
                    "{id:?} alt={alt} L{}: per-tick {per_tick}, want {want} (098c w3a)",
                    i + 1
                );
            }
        }
    }

    fn near(a: Fix64, b: f64, tol: f64) -> bool {
        (a.to_num::<f64>() - b).abs() < tol
    }

    // ===== 098b 名册数值对账（PORT_098B_DECISIONS.md M1 §9 数值对账） =====
    // 每个断言都注明 port_spec_098b.json / abilities_consolidated_098b.md 的来源；
    // 改动 def 数值前先回知识库对账，改知识库后同步更新此处。

    #[test]
    fn s000_fireball_matches_spec() {
        // spec S000：CD 4.8 恒定（等级上限 10 = 098c R002 研究 cap 9 + 起点 1，L9953）；
        // speed 1000 / radius 25 / life (1+.1*oi)=1.0；
        // consolidated：gX = 6.3+.7*Xv，JI = 1.1*eb（M1 eb=1）；点燃 = (6+1.5L)*jn²，2.5s。
        let def = DefTable::def(SkillId::S000);
        assert_eq!(def.name, "火球");
        assert_eq!(DefTable::max_level(SkillId::S000), 10, "火球等级上限应 10（098c R002 cap 9）");
        let s1 = def.stats_at(1);
        assert!(near(s1.cooldown, 4.8, 1e-3), "L1 CD 应 4.8，实际 {:?}", s1.cooldown);
        assert!(near(s1.damage, 7.0, 1e-3), "L1 gX 应 6.3+0.7×1=7.0，实际 {:?}", s1.damage);
        let s10 = def.stats_at(10);
        assert!(near(s10.cooldown, 4.8, 1e-3), "L10 CD 应仍 4.8（恒定），实际 {:?}", s10.cooldown);
        assert!(near(s10.damage, 6.3 + 0.7 * 10.0, 1e-3), "L10 gX 应 6.3+0.7×10，实际 {:?}", s10.damage);
        assert!(near(s10.extra, 3.0 + 0.5 * 10.0, 1e-3), "L10 燃烧总量应 3+0.5×10（098c `ab`：ZO=2.5*(1.2+0.2L)），实际 {:?}", s10.extra);
        match def.effect {
            SkillEffect::Warlock098b { proj: W098bProjKind::Straight, speed, radius, life, kb_ji, ignite, .. } => {
                assert!(near(speed, 1000.0, 1e-3), "speed 应 1000（spec），实际 {speed:?}");
                assert!(near(radius, 25.0, 1e-3), "radius 应 25（spec），实际 {radius:?}");
                assert!(near(life, 1.0, 1e-3), "life 应 (1+.1*ei)=1.0，实际 {life:?}");
                // 098c `ib`(10283)：`mI(nr,Vr,6.3+.7*Xv[nr],1)` → 击退系数 1.0（不是 1.1）。
                assert!(near(kb_ji, 1.0, 1e-3), "JI 应 1.0（098c mI(...,1)），实际 {kb_ji:?}");
                // 098c：无杖火球不点燃（点燃是火焰法杖专属，`Ab` 里按 `iV[$D+24*ri]` 分两支）。
                assert!(ignite.is_none(), "无杖火球不应带点燃");
            }
            ref e => panic!("S000 effect 应为 Warlock098b(Straight)，实际 {e:?}"),
        }
    }

    #[test]
    fn s003_homing_matches_spec() {
        // spec S003：CD 15→9.5（9 级，步长 -0.6875）；speed 900 / radius 29 / life 4.5。
        let def = DefTable::def(SkillId::S003);
        assert_eq!(def.name, "追踪弹");
        let s1 = def.stats_at(1);
        let s9 = def.stats_at(9);
        assert!(near(s1.cooldown, 15.0, 1e-3), "L1 CD 应 15（spec l1），实际 {:?}", s1.cooldown);
        assert!(near(s9.cooldown, 9.5, 1e-2), "L9 CD 应 9.5（spec lmax），实际 {:?}", s9.cooldown);
        // 伤害（098c JASS `cX = 6 + 1*Ur`，Ur = D 槽等级计数 = L）：`6 + L` → L1=7 / L9=15。
        // w3a tooltip（L1 7.0 … L9 15.0）逐档实证。
        assert!(near(s1.damage, 7.0, 1e-3), "L1 基础伤害应 7（6+1*Ur），实际 {:?}", s1.damage);
        assert!(near(s9.damage, 15.0, 1e-2), "L9 基础伤害应 15（6+9*Ur），实际 {:?}", s9.damage);
        match def.effect {
            SkillEffect::Warlock098b { proj: W098bProjKind::Homing, speed, radius, life, ignite, kb_ji, .. } => {
                assert!(near(speed, 900.0, 1e-3), "speed 应 900（spec），实际 {speed:?}");
                assert!(near(radius, 29.0, 1e-3), "radius 应 Dr=29（spec），实际 {radius:?}");
                assert!(near(life, 4.5, 1e-3), "life 应 4.5*(1+.15*oi)=4.5，实际 {life:?}");
                assert!(ignite.is_none(), "追踪弹无点燃");
                // 098c `lb` 同主分支：`tI(nr,kb(nr),1.3,...)`（自撞 `Hr` 分支为 `TI(...,1,...)`，在 world.rs 覆盖）。
                assert!(near(kb_ji, 1.3, 1e-3), "S003 AoE 击退系数应 1.3，实际 {kb_ji:?}");
            }
            ref e => panic!("S003 effect 应为 Warlock098b(Homing)，实际 {e:?}"),
        }
    }

    #[test]
    fn s004_boomerang_matches_spec() {
        // spec S004：CD 16→8.2（9 级，步长 -0.975）；radius 38；speed 1500；gX = 7.2+.8×L。
        let def = DefTable::def(SkillId::S004);
        assert_eq!(def.name, "回旋镖");
        let s1 = def.stats_at(1);
        let s9 = def.stats_at(9);
        assert!(near(s1.cooldown, 16.0, 1e-3), "L1 CD 应 16（spec l1），实际 {:?}", s1.cooldown);
        assert!(near(s9.cooldown, 8.2, 1e-2), "L9 CD 应 8.2（spec lmax），实际 {:?}", s9.cooldown);
        assert!(near(s1.damage, 7.2, 1e-3), "L1 gX 应 7.2，实际 {:?}", s1.damage);
        assert!(near(s9.damage, 7.2 + 0.8 * 8.0, 1e-3), "L9 gX 应 13.6，实际 {:?}", s9.damage);
        match def.effect {
            SkillEffect::Warlock098b { proj: W098bProjKind::Boomerang, speed, radius, kb_ji, .. } => {
                assert!(near(radius, 38.0, 1e-3), "radius 应 38（098c Rv），实际 {radius:?}");
                assert!(near(speed, 1500.0, 1e-3), "前向初速应 1500（098c $5DC），实际 {speed:?}");
                // 098c `Sb`：`local real PI=.95`（11352）→ `mI(nr,Vr,6.4+.8*Xv,PI)`。
                assert!(near(kb_ji, 0.95, 1e-3), "S004 击退系数应 0.95，实际 {kb_ji:?}");
            }
            ref e => panic!("S004 effect 应为 Warlock098b(Boomerang)，实际 {e:?}"),
        }
    }

    #[test]
    fn s005_s006_s007_s010_match_spec() {
        // S005 反射盾：CD 25→14（9 级）；dur 2.6+0.2L → L1 2.8。
        let d = DefTable::def(SkillId::S005);
        assert_eq!(d.name, "反射盾");
        assert!(near(d.stats_at(1).cooldown, 25.0, 1e-3));
        assert!(near(d.stats_at(9).cooldown, 14.0, 1e-2), "L9 CD 应 14，实际 {:?}", d.stats_at(9).cooldown);
        assert!(near(d.stats_at(1).duration, 2.8, 1e-3), "L1 盾时长应 2.6+0.2=2.8");
        // S006 时光回溯：CD 22→12（8 级）；delay 3.6 恒定。
        let d = DefTable::def(SkillId::S006);
        assert_eq!(d.name, "时光回溯");
        assert!(near(d.stats_at(1).cooldown, 22.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 12.0, 1e-2), "L8 CD 应 12，实际 {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).duration, 3.6, 1e-3) && near(d.stats_at(8).duration, 3.6, 1e-3));
        // S007 急行：CD 21 恒定；dur 6.2+0.8L → L1 7.0；**平加** +35 移速（098c `gR(hR+35)`）。
        let d = DefTable::def(SkillId::S007);
        assert_eq!(d.name, "急行");
        assert!(near(d.stats_at(1).duration, 7.0, 1e-3));
        match d.effect {
            SkillEffect::W098bUtility { kind: W098bUtilKind::Haste, speed, .. } => {
                assert!(near(speed, 35.0, 1e-3), "S007 应为平加 +35（今承载平加量）");
            }
            ref e => panic!("S007 effect 错：{e:?}"),
        }
        // S010 疾风步·冲锋（A 形态）：CD 30→17；dur 3.1；+200 移速。
        let d = DefTable::def(SkillId::S010);
        assert_eq!(d.name, "疾风步·冲锋");
        assert!(near(d.stats_at(1).cooldown, 30.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 17.0, 1e-1), "L8 CD should be ~17, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).duration, 3.1, 1e-3));
        match d.effect {
            SkillEffect::W098bUtility { kind: W098bUtilKind::Charge, speed, .. } => {
                assert!(near(speed, 200.0, 1e-3), "S010A 平加 +200（098c RB: hR+Dr, Dr=200）");
            }
            ref e => panic!("S010 effect err: {e:?}"),
        }
        // B 形态（def_alt）：隐身 +100 速 4s
        let alt = DefTable::def_alt(SkillId::S010).expect("S010 should have alt form");
        assert_eq!(alt.name, "疾风步·隐身");
        assert!(matches!(alt.effect, SkillEffect::W098bUtility { kind: W098bUtilKind::Windwalk, .. }));
    }

    #[test]
    fn s011_s012_s013_match_spec() {
        // S011 闪现：CD 16→5.5（9 级）；距离 700+70L → L1 770 / L9 1330。
        let d = DefTable::def(SkillId::S011);
        assert_eq!(d.name, "瞬间移动");
        assert!(near(d.stats_at(1).cooldown, 16.0, 1e-3));
        assert!(near(d.stats_at(9).cooldown, 5.5, 1e-2), "L9 CD 应 5.5，实际 {:?}", d.stats_at(9).cooldown);
        assert!(near(d.stats_at(1).max_distance, 770.0, 1e-3), "L1 距离应 700+70");
        assert!(near(d.stats_at(9).max_distance, 700.0 + 70.0 * 9.0, 1e-3), "L9 距离应 700+70×9");
        // S012 冲撞：速度 1300 恒定；射程 098c 700→1100（9 级原斜率，L1 700）；伤害 5.4+0.4L。
        let d = DefTable::def(SkillId::S012);
        assert_eq!(d.name, "冲撞·突击");
        assert!(near(d.stats_at(1).max_distance, 700.0, 1e-3));
        assert!(near(d.stats_at(1).damage, 5.4, 1e-3));
        match d.effect {
            SkillEffect::W098bUtility { kind: W098bUtilKind::Dash, speed, .. } => {
                assert!(near(speed, 1300.0, 1e-3), "冲刺速度应 Hr=1300/s");
            }
            ref e => panic!("S012 effect 错：{e:?}"),
        }
        // S013 换位：CD 16→6（098c L8=6，原斜率）；射程 900。
        let d = DefTable::def(SkillId::S013);
        assert_eq!(d.name, "移形换位·置换");
        assert!(near(d.stats_at(1).cooldown, 16.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 6.0, 1e-1), "L8 CD should be ~6, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).max_distance, 900.0, 1e-3), "range should be 900");
    }

    #[test]
    fn s017_s018_s019_match_spec() {
        // S017 禁锢·缠绕（A 形态）：098c 缠绕分支 CD 25→10；持续 `yc` 代码 = 4.25→6.0（非 tooltip 4.5）。
        let d = DefTable::def(SkillId::S017);
        assert_eq!(d.name, "禁锢·缠绕");
        assert!(near(d.stats_at(1).cooldown, 25.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 10.0, 1e-1), "L8 CD should be ~10, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).duration, 4.25, 1e-3), "L1 bind duration = 4+.25*1 = 4.25（098c yc）");
        assert!(near(d.stats_at(1).damage, 0.0, 1e-6), "098c eC 无直接伤害（只 yc 禁锢）");
        match d.effect {
            SkillEffect::Warlock098b { speed, radius, on_hit: W098bOnHit::Cripple, .. } => {
                assert!(near(speed, 1000.0, 1e-3) && near(radius, 39.0, 1e-3));
            }
            ref e => panic!("S017 effect 错：{e:?}"),
        }
        // S018 引力·暗物质（A 形态）：CD 26 恒定（w3a Gravity acdn）；拉拽半径 600 / 伤害半径 274（098c `hc`）。
        let d = DefTable::def(SkillId::S018);
        assert_eq!(d.name, "引力·暗物质");
        assert!(near(d.stats_at(1).cooldown, 26.0, 1e-3) && near(d.stats_at(5).cooldown, 26.0, 1e-3));
        let s5 = d.stats_at(5);
        assert!(near(s5.speed, 400.0, 1e-3) && near(s5.radius, 600.0, 1e-3), "flying field speed 400, pull radius 600");
        assert!(near(s5.duration, 2.25, 1e-2), "dark matter lifetime ≈ 2.25s (900/400)");
        // 伤害为每秒 DPS：098c 每 tick 0.3（L1）但受 `je` 门控（每 6 tick≈0.18s）→ ×5.556。
        assert!(near(d.stats_at(1).damage, 0.3 / 0.18, 1e-3), "L1 dark matter DPS ≈ 1.67, got {:?}", d.stats_at(1).damage);
        assert!(near(s5.damage, (0.3 + 0.2 * 4.0) / 0.18, 1e-2), "L5 DPS ≈ 6.1, got {:?}", s5.damage);
        assert!(near(d.stats_at(1).extra, 12.0, 1e-3), "L1 Force should be 12");
        assert!(near(s5.extra, 16.0, 1e-1), "L5 Force should be ~16, got {:?}", s5.extra);
        // S019 锁链·钩引（A 形态）：CD 17→8（098c L9=8，原斜率）；radius 35；拉拽+0.5s 定身。
        let d = DefTable::def(SkillId::S019);
        assert_eq!(d.name, "锁链·钩引");
        assert!(near(d.stats_at(1).cooldown, 17.0, 1e-3));
        assert!(near(d.stats_at(9).cooldown, 8.0, 1e-1), "L9 CD should be ~8, got {:?}", d.stats_at(9).cooldown);
        match d.effect {
            SkillEffect::Warlock098b { radius, on_hit: W098bOnHit::ChainPull, .. } => {
                assert!(near(radius, 35.0, 1e-3));
            }
            ref e => panic!("S019 effect 错：{e:?}"),
        }
    }

    #[test]
    fn s001_s020_s021_match_spec() {
        // S001 天罚：CD 3.0 恒；windup 0.7（cast_time）；半径 250、伤害 $A=10 恒定。
        let d = DefTable::def(SkillId::S001);
        assert_eq!(d.name, "天罚");
        let s1 = d.stats_at(1);
        assert!(near(s1.cooldown, 3.0, 1e-3) && near(s1.windup, 0.7, 1e-3));
        assert!(near(s1.damage, 10.0, 1e-3));
        match d.effect {
            SkillEffect::W098bNova { kind: W098bNovaKind::Smiting, radius, .. } => {
                assert!(near(radius, 250.0, 1e-3));
            }
            ref e => panic!("S001 effect 错：{e:?}"),
        }
        // S020 灾变：CD 3.0；伤害 11→13（098c Cataclysm，精确对齐）、半径 300 基础。
        let d = DefTable::def(SkillId::S020);
        assert_eq!(d.name, "灾变");
        assert!(near(d.stats_at(1).damage, 11.0, 1e-3));
        match d.effect {
            SkillEffect::W098bNova { kind: W098bNovaKind::Catastrophe, radius, .. } => {
                assert!(near(radius, 300.0, 1e-3));
            }
            ref e => panic!("S020 effect 错：{e:?}"),
        }
        // S021 虔诚：CD 3.0；伤敌 = 10+血剑（QC 与 mC 同式）。
        let d = DefTable::def(SkillId::S021);
        assert_eq!(d.name, "虔诚");
        assert!(near(d.stats_at(1).damage, 10.0, 1e-3));
        match d.effect {
            SkillEffect::W098bNova { kind: W098bNovaKind::Devotion, radius, .. } => {
                assert!(near(radius, 250.0, 1e-3));
            }
            ref e => panic!("S021 effect 错：{e:?}"),
        }
    }

    #[test]
    fn roster_matches_098b_catalog_names() {
        // 与 abilities_098b.md 官方名录逐一对账（2026-09-05 全量核对：无一错挂）。
        let expected: &[(SkillId, &str)] = &[
            (SkillId::S000, "火球"),
            (SkillId::S001, "天罚"),
            (SkillId::S002, "闪电"),
            (SkillId::S003, "追踪弹"),
            (SkillId::S004, "回旋镖"),
            (SkillId::S005, "反射盾"),
            (SkillId::S006, "时光回溯"),
            (SkillId::S007, "急行"),
            (SkillId::S008, "陨石"),
            (SkillId::S009, "分裂弹·目标"),
            (SkillId::S010, "疾风步·冲锋"),
            (SkillId::S011, "瞬间移动"),
            (SkillId::S012, "冲撞·突击"),
            (SkillId::S013, "移形换位·置换"),
            (SkillId::S014, "汲取·减速"),
            (SkillId::S015, "火焰喷射·流射"),
            (SkillId::S016, "弹跳弹"),
            (SkillId::S017, "禁锢·缠绕"),
            (SkillId::S018, "引力·暗物质"),
            (SkillId::S019, "锁链·钩引"),
            (SkillId::S020, "灾变"),
            (SkillId::S021, "虔诚"),
        ];
        for (id, name) in expected {
            let d = DefTable::def(*id);
            assert_eq!(d.name, *name, "{id:?} 名称应与官方名录一致");
            // 实装技能不得是 Unimplemented 占位
            assert!(!matches!(d.effect, SkillEffect::Unimplemented), "{id:?} 应有真实效果");
        }
        // 未实装占位：名称带「未实装」标记，效果为 Unimplemented，学习界面不可选
        for id in [SkillId::S023, SkillId::S024, SkillId::S030, SkillId::S031, SkillId::S032] {
            let d = DefTable::def(id);
            assert!(d.name.contains("未实装"), "{id:?} 占位应标注未实装");
            assert!(matches!(d.effect, SkillEffect::Unimplemented));
            let all_trees = [
                SkillTree::C, SkillTree::R, SkillTree::E, SkillTree::D,
                SkillTree::Y, SkillTree::T, SkillTree::F, SkillTree::G,
            ];
            for tree in all_trees {
                assert!(
                    !tree.skills_in_tree().contains(&id),
                    "{id:?} 不应出现在学习可选列表"
                );
            }
        }
    }

    #[test]
    fn warlock098b_defs_bypass_legacy_scaling() {
        // 098b 数值已是 war3 尺度，直通 DefTable::def、绝不经过 legacy_scale_def 缩放
        //（若误缩放，S000 speed 会变成 1000*65.625 之类的荒谬值）。
        match DefTable::def(SkillId::S000).effect {
            SkillEffect::Warlock098b { speed, .. } => {
                assert!(near(speed, 1000.0, 1e-3), "098b speed 不得被 legacy 缩放，实际 {speed:?}");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn s002_lightning_matches_spec() {
        // detailed hb：伤害 6+1×L（L1=7）；射程 (1+0.15*oi)×600=600；spec CD 16.5→12（9 级）。
        let def = DefTable::def(SkillId::S002);
        assert_eq!(def.name, "闪电");
        let s1 = def.stats_at(1);
        let s9 = def.stats_at(9);
        assert!(near(s1.cooldown, 16.5, 1e-3), "L1 CD 应 16.5，实际 {:?}", s1.cooldown);
        assert!(near(s9.cooldown, 12.0, 1e-2), "L9 CD 应 12.0，实际 {:?}", s9.cooldown);
        assert!(near(s1.damage, 7.0, 1e-3), "L1 伤害应 6+1=7，实际 {:?}", s1.damage);
        assert!(near(s9.damage, 6.0 + 9.0, 1e-3), "L9 伤害应 6+9，实际 {:?}", s9.damage);
        match def.effect {
            SkillEffect::W098bBolt { range, kb_ji } => {
                assert!(near(range, 600.0, 1e-3), "射程应 600，实际 {range:?}");
                // 098c `Bb` 命中：`mI(cb,db,cX,.95)`（10821）。
                assert!(near(kb_ji, 0.95, 1e-3), "S002 击退系数应 0.95，实际 {kb_ji:?}");
            }
            ref e => panic!("S002 effect 应为 W098bBolt，实际 {e:?}"),
        }
    }

    #[test]
    fn s008_meteor_matches_spec() {
        // 098c `iB`（运动学已改为无弹体落点定时爆炸）/`oB`（爆炸）：
        // 伤害 `Zb = 12+2L`（L 1-based → L1=14、L8=28）；CD 20→16.5（逐档）；
        // 爆炸半径/衰减由 cast 与 `explode_at` 按 `210×√(1+.25xi)` / `400+40xi` 计算（见 world.rs）。
        let def = DefTable::def(SkillId::S008);
        assert_eq!(def.name, "陨石");
        let s1 = def.stats_at(1);
        let s8 = def.stats_at(8);
        assert!(near(s1.cooldown, 20.0, 1e-3), "L1 CD should be 20, got {:?}", s1.cooldown);
        assert!(near(s8.cooldown, 16.5, 1e-1), "L8 CD should be ~16.5, got {:?}", s8.cooldown);
        assert!(near(s1.damage, 14.0, 1e-3), "L1 Zb should be 14, got {:?}", s1.damage);
        assert!(near(s8.damage, 12.0 + 2.0 * 8.0, 1e-3), "L8 Zb should be 12+2x8, got {:?}", s8.damage);
        match def.effect {
            SkillEffect::Warlock098b { kb_ji, ignite, blast, .. } => {
                // 爆炸改由 `DelayedBlast` 承担，def 不再持有 ignite/blast。
                assert!(ignite.is_none() && blast.is_none(), "陨石改由 DelayedBlast 承担，def 不应再带 ignite/blast");
                // 098c `oB`：`mI(nr,gX,Zb(...),.75)`（11581）→ 击退系数 0.75（旧 0.8）。
                assert!(near(kb_ji, 0.75, 1e-3), "S008A 击退系数应 0.75，实际 {kb_ji:?}");
            }
            ref e => panic!("S008 effect 应为 Warlock098b，实际 {e:?}"),
        }
    }

    #[test]
    fn s008b_magma_kb_matches_spec() {
        // 098c `EB` 爆炸：`tI(nr,cX,.6,...)`（11798）→ 击退系数 0.6（旧值 0.8）。
        let alt = DefTable::def_alt(SkillId::S008).expect("S008 应有 B 形态");
        assert_eq!(alt.name, "岩浆");
        match alt.effect {
            SkillEffect::Warlock098b { proj: W098bProjKind::Magma, kb_ji, .. } => {
                assert!(near(kb_ji, 0.6, 1e-3), "S008B 击退系数应 0.6，实际 {kb_ji:?}");
            }
            ref e => panic!("S008B effect 应为 Warlock098b(Magma)，实际 {e:?}"),
        }
    }

    #[test]
    fn neutral_name_strips_alt_suffix() {
        // 多形态技能：外层应显示中性名（去掉 ·形态 后缀），不随切换闪变
        assert_eq!(DefTable::neutral_name(SkillId::S009), "分裂弹");
        assert_eq!(DefTable::neutral_name(SkillId::S013), "移形换位");
        // 单形态技能：无后缀，原样返回
        assert_eq!(DefTable::neutral_name(SkillId::S000), "火球");
        assert_eq!(DefTable::neutral_name(SkillId::S001), "天罚");
        assert_eq!(DefTable::neutral_name(SkillId::S002), "闪电");
    }

    /// 技能描述中提到的形态名必须与 `def_for(..).name` 一致（防止改形态名后描述走失）。
    #[test]
    fn desc_mentions_actual_form_names() {
        for v in 0..=70u32 {
            let s = SkillId::from_u32(v);
            if !DefTable::has_alt(s) {
                continue;
            }
            let d = DefTable::desc(s);
            let a = DefTable::def_for(s, false).name;
            let b = DefTable::def_for(s, true).name;
            assert!(d.contains(a), "{s:?} 描述未提到形态A名「{a}」：{d}");
            assert!(d.contains(b), "{s:?} 描述未提到形态B名「{b}」：{d}");
        }
    }

    #[test]
    fn form_suffix_returns_alt_part_without_panic() {
        // 多形态技能：form_suffix 返回 · 之后的形态名（目标/区域），且不在多字节字符内越界
        assert_eq!(DefTable::form_suffix(SkillId::S009, false), "目标");
        assert_eq!(DefTable::form_suffix(SkillId::S009, true), "区域");
        assert_eq!(DefTable::form_suffix(SkillId::S013, true), "搬运");
        // 单形态技能：无后缀返回空串（HUD 角标据此不显示）
        assert_eq!(DefTable::form_suffix(SkillId::S000, false), "");
    }

    #[test]
    fn s009_s014_s015_s016_match_spec() {
        // S009 分裂弹·目标（A 形态）：CD 30→20（20 级）；radius 50；伤害随等级 3.0→6.5（098c 工具提示）。
        let d = DefTable::def(SkillId::S009);
        assert_eq!(d.name, "分裂弹·目标");
        assert!(near(d.stats_at(1).cooldown, 30.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 20.0, 1e-1), "L8 CD should be ~20, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).damage, 3.0, 1e-3), "L1 damage should be 3.0");
        assert!(near(d.stats_at(8).damage, 6.5, 1e-1), "L8 damage should be ~6.5, got {:?}", d.stats_at(8).damage);
        match d.effect {
            SkillEffect::Warlock098b { radius, kb_ji, .. } => {
                assert!(near(radius, 50.0, 1e-3));
                assert!(near(kb_ji, 1.4, 1e-3));
            }
            ref e => panic!("S009 effect 错：{e:?}"),
        }
        // S014 汲取·减速（A 形态）：CD 22→16.5（098c L8=16.5，原斜率）；speed 700 / radius 27；M1 近似 gX=6+1.0L、合并 JI=0.8。
        let d = DefTable::def(SkillId::S014);
        assert_eq!(d.name, "汲取·减速");
        assert!(matches!(d.effect, SkillEffect::Warlock098b { on_hit: W098bOnHit::DrainSlow, .. }));
        let alt14 = DefTable::def_alt(SkillId::S014).expect("S014 应有 B 形态");
        assert_eq!(alt14.name, "汲取·削弱");
        // 098c `vc`/`oc`：伤害 A = `5+L`（6…13）、B = `4+L`（5…12）。
        assert!(near(d.stats_at(1).damage, 6.0, 1e-3) && near(d.stats_at(8).damage, 13.0, 1e-3), "S014A 伤害 5+L");
        assert!(near(alt14.stats_at(1).damage, 5.0, 1e-3) && near(alt14.stats_at(8).damage, 12.0, 1e-3), "S014B 伤害 4+L");
        assert!(near(d.stats_at(1).cooldown, 22.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 16.5, 1e-1), "L8 CD should be ~16.5, got {:?}", d.stats_at(8).cooldown);
        match d.effect {
            SkillEffect::Warlock098b { speed, radius, kb_ji, life, .. } => {
                assert!(near(speed, 700.0, 1e-3) && near(radius, 27.0, 1e-3) && near(kb_ji, 0.2, 1e-3));
                // 098c `ev=Rr/700`（射程上限 700×(1+.1ei)）→ 无点目标时回退 700/700=1.0s
                assert!(near(life, 1.0, 1e-3), "S014A 回退寿命应为 1.0s，got {life:?}");
            }
            ref e => panic!("S014 effect 错：{e:?}"),
        }
        match alt14.effect {
            SkillEffect::Warlock098b { speed, radius, life, kb_ji, .. } => {
                assert!(near(speed, 900.0, 1e-3) && near(radius, 35.0, 1e-3));
                // 098c `oc` 敌方分支 `mI(nr,Vr,ZO,.6)`（13132）→ 60% 击退（与 S015 簇射的 65% 同一套 `lI` 语义）
                assert!(near(kb_ji, 0.6, 1e-3), "S014B 击退系数应为 0.6，got {kb_ji:?}");
                // 098c `ev=(1+.1ei)*.12` → 到期 `ic` 续 `(1+.1ei)` → **首段 0.12s**（world.rs 两段状态机实现）
                assert!(near(life, 0.12, 1e-3), "S014B 首段寿命应为 0.12s，got {life:?}");
            }
            ref e => panic!("S014B effect 错：{e:?}"),
        }
        // S015 火焰喷射·流射（A 形态）——**098c 校准（w3a 完整 8 档）**：单发 2.6→4.0、
        // missiles 6→13、CD 16→9。（旧值取自 spells.json 采样的 7 档 2.6→3.8 / [6,12] / [16,10]，已按 w3a 更正）
        // 每 0.08s 一发、摆射 0.3 rad；连发数随等级 6→13（走 growth.extra_* → stats.extra）。
        let d = DefTable::def(SkillId::S015);
        assert_eq!(d.name, "火焰喷射·流射");
        assert!(near(d.stats_at(1).cooldown, 16.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 9.0, 1e-1), "L8 CD should be ~9, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).damage, 2.6, 1e-3), "L1 damage should be 2.6");
        assert!(near(d.stats_at(8).damage, 4.0, 1e-1), "L8 damage should be ~4.0, got {:?}", d.stats_at(8).damage);
        match d.effect {
            SkillEffect::Sweep { count, cadence, turn_step, .. } => {
                assert_eq!(count, 6, "流射 L1 应 6 发（098c missiles[0]）");
                assert!((cadence - 0.08).abs() < 1e-6, "每发间隔 0.08s");
                assert!((turn_step - 0.3).abs() < 1e-6, "每发摆 0.3 rad");
            }
            ref e => panic!("S015 effect 错：{e:?}"),
        }
        // 连发数随等级成长：098c missiles 6→13（8 档），走 stats.extra
        let n20 = d.stats_at(8).extra.to_num::<f64>().round() as u32;
        assert_eq!(n20, 13, "L8 missile count should be 13, got {}", n20);
        // B 形态：簇射 = 5 道、每道步长 5.5°（±11°），伤害 3.0+0.4L（098c "Fires 5 missiles at once" 3.0→5.8，8 档）
        let alt15 = DefTable::def_alt(SkillId::S015).expect("S015 应有 B 形态");
        assert_eq!(alt15.name, "火焰喷射·簇射");
        assert!(near(alt15.stats_at(1).damage, 3.0, 1e-3));
        match alt15.effect {
            SkillEffect::Warlock098b { count, spread_step, radius, .. } => {
                assert_eq!(count, 5, "簇射应锥形 5 道");
                assert!((spread_step - 5.5_f64.to_radians()).abs() < 1e-6, "每道步长 5.5°（098c Xr=5.5°*Er）");
                assert!(near(radius, 22.0, 1e-3));
            }
            ref e => panic!("S015 effect 错：{e:?}"),
        }
        // S016 弹跳弹：CD 20→13（098c 工具提示，8 档原斜率）；speed 900 / radius 38；gX=5+L → L1=6。
        let d = DefTable::def(SkillId::S016);
        assert_eq!(d.name, "弹跳弹");
        assert!(near(d.stats_at(1).cooldown, 20.0, 1e-3));
        assert!(near(d.stats_at(8).cooldown, 13.0, 1e-1), "L8 CD should be ~13, got {:?}", d.stats_at(8).cooldown);
        assert!(near(d.stats_at(1).damage, 6.0, 1e-3));
        match d.effect {
            SkillEffect::Warlock098b { proj: W098bProjKind::Bounce, speed, radius, .. } => {
                assert!(near(speed, 900.0, 1e-3) && near(radius, 38.0, 1e-3));
            }
            ref e => panic!("S016 effect 应为 Warlock098b(Bounce)，实际 {e:?}"),
        }
    }

    /// 逐档冷却（098c 非线性）：S009 CD L4 应为 24（线性会得 25.71）。
    #[test]
    fn per_level_cooldown_matches_098c() {
        let d = DefTable::def(SkillId::S009);
        assert!(near(d.stats_at(1).cooldown, 30.0, 1e-3));
        assert!(near(d.stats_at(4).cooldown, 24.0, 1e-3), "L4 should be 24 (098c), got {:?}", d.stats_at(4).cooldown);
        assert!(near(d.stats_at(8).cooldown, 20.0, 1e-3));
        // w3a `acdn` 实证的逐档表（非线性，线性近似会错）：
        let s2 = DefTable::def(SkillId::S002);
        assert!(near(s2.stats_at(2).cooldown, 15.5, 1e-3), "S002 L2=15.5");
        assert!(near(s2.stats_at(9).cooldown, 12.0, 1e-3), "S002 L9=12.0");
        let s5 = DefTable::def(SkillId::S005);
        assert!(near(s5.stats_at(2).cooldown, 22.5, 1e-3), "S005 L2=22.5");
        assert!(near(s5.stats_at(9).cooldown, 14.0, 1e-3), "S005 L9=14.0");
        let s3 = DefTable::def(SkillId::S003);
        assert!(near(s3.stats_at(2).cooldown, 13.5, 1e-3), "S003 L2=13.5");
        let s4 = DefTable::def(SkillId::S004);
        assert!(near(s4.stats_at(2).cooldown, 13.9, 1e-3), "S004 L2=13.9");
        let s6 = DefTable::def(SkillId::S006);
        assert!(near(s6.stats_at(2).cooldown, 19.5, 1e-3), "S006 L2=19.5");
        let s8 = DefTable::def(SkillId::S008);
        assert!(near(s8.stats_at(2).cooldown, 19.5, 1e-3), "S008 L2=19.5");
        let s11 = DefTable::def(SkillId::S011);
        assert!(near(s11.stats_at(2).cooldown, 13.5, 1e-3), "S011 L2=13.5");
        let s13 = DefTable::def(SkillId::S013);
        assert!(near(s13.stats_at(2).cooldown, 13.5, 1e-3), "S013 L2=13.5");
        let s18 = DefTable::def(SkillId::S018);
        assert!(near(s18.stats_at(1).cooldown, 26.0, 1e-3), "S018 CD=26（w3a，非 25）");
    }

    #[test]
    fn growth_scales_with_level() {
        let def = DefTable::def(SkillId::Rock);
        let s1 = def.stats_at(1);
        let s3 = def.stats_at(3);
        // 等级3的伤害应高于等级1（基础 + 2× 斜率）
        assert!(s3.damage > s1.damage);
        assert!(near(s1.damage, 10.0, 1e-3));
        assert!(near(s3.damage, 14.0, 1e-3));
    }

    #[test]
    fn cooldown_scales_with_skill_level() {
        let mut caster = Caster::new();
        caster.begin_cooldown(SkillId::S012, 1, false);
        let l1 = caster.cooldown_remaining(SkillId::S012);
        caster.begin_cooldown(SkillId::S012, 9, false);
        let l9 = caster.cooldown_remaining(SkillId::S012);
        assert!(l9 < l1, "S012 cooldown should drop with level: {l1} -> {l9}");
        assert_eq!(l9, DefTable::def(SkillId::S012).stats_at(9).cooldown);
    }

    #[test]
    fn cooldown_blocks_recast() {
        let mut caster = Caster::new();
        let def = DefTable::def(SkillId::Blink);
        // 施放：进入前摇
        let r = caster.try_cast(&def, 1, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)), Vec2::ZERO, Fix64::ONE);
        assert!(r.is_ok());
        assert!(matches!(caster.phase(), CastPhase::Windup { .. }));
        // 前摇未满时再次施放 → Busy
        let r2 = caster.try_cast(&def, 1, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)), Vec2::ZERO, Fix64::ONE);
        assert_eq!(r2, Err(CastError::Busy));
    }

    #[test]
    fn interrupt_cancels_windup() {
        let mut caster = Caster::new();
        let def = DefTable::def(SkillId::Rock);
        caster.try_cast(&def, 1, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)), Vec2::ZERO, Fix64::ONE).unwrap();
        caster.interrupt();
        assert!(matches!(caster.phase(), CastPhase::Idle));
    }

    #[test]
    fn windup_completes_then_recovery() {
        let mut caster = Caster::new();
        let def = DefTable::def(SkillId::Rock); // windup_base = 0.2
        caster.try_cast(&def, 1, Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)), Vec2::ZERO, Fix64::ONE).unwrap();
        let dt = Fix64::from_num(0.12);
        // 分两步推：第一步未满，第二步完成
        assert!(caster.advance(dt).is_none());
        let fired = caster.advance(dt);
        assert!(fired.is_some());
        assert!(matches!(caster.phase(), CastPhase::Recovery { .. }));
        // 后摇结束后回到 Idle
        for _ in 0..8 {
            caster.advance(dt);
        }
        assert!(matches!(caster.phase(), CastPhase::Idle));
    }

    #[test]
    fn cast_max_distance_matches_098c_caps() {
        let m = |id, alt, lv, tm| cast_max_distance(id, alt, lv, tm).map(|v| v.to_num::<f64>());
        assert_eq!(m(SkillId::S008, false, 1, 0), Some(1200.0), "meteor aran=1200");
        assert_eq!(m(SkillId::S008, true, 1, 0), Some(800.0), "magma keeps projectile reach (400*2)");
        assert_eq!(m(SkillId::S009, false, 1, 0), Some(700.0));
        assert_eq!(m(SkillId::S009, false, 1, 10), Some(1400.0), "700*(1+.1*time mastery)");
        assert_eq!(m(SkillId::S014, false, 1, 5), Some(1050.0));
        assert_eq!(m(SkillId::S012, false, 1, 10), Some(1400.0), "S012 700*(1+.1*time)");
        assert_eq!(m(SkillId::S012, true, 1, 10), None, "S012B phoenix has no cast range");
        assert_eq!(cast_range_limit(SkillId::S012, true, 1, 10), None, "S012B no range clamp");
        assert_eq!(m(SkillId::S013, false, 1, 10), Some(1800.0), "S013A 900*(1+.1*time)");
        assert!(m(SkillId::S016, false, 1, 10).unwrap() > m(SkillId::S016, false, 1, 0).unwrap());
        assert!(m(SkillId::S000, false, 1, 0).unwrap() > 0.0);
        assert_eq!(m(SkillId::S000, false, 1, 10), Some(2000.0), "fireball 1000*(1+.1*time)");
        assert_eq!(m(SkillId::S008, true, 1, 10), Some(1600.0), "magma 800*(1+.1*time)");
        let ratio = |id: SkillId| {
            let a = m(id, false, 1, 0).unwrap();
            let b = m(id, false, 1, 10).unwrap();
            b / a
        };
        assert!((ratio(SkillId::S002) - 2.5).abs() < 0.01, "bolt range +15%/level (10 levels => 2.5x)");
        assert!((ratio(SkillId::S003) - 2.5).abs() < 0.01, "S003 projectile reach +15%/level");
        assert!((ratio(SkillId::S004) - 2.5).abs() < 0.01, "S004 boomerang reach +15%/level");
        assert!(m(SkillId::S011, false, 1, 0).unwrap() >= 770.0, "blink growth range");
        // 只有“真正的施法距离”才用于权威 clamp；投射物航程（S000/S016 等）不 clamp。
        assert_eq!(cast_range_limit(SkillId::S008, false, 1, 0), Some(Fix64::from_num(1200.0)));
        assert_eq!(cast_range_limit(SkillId::S000, false, 1, 0), None);
        assert_eq!(cast_range_limit(SkillId::S016, false, 1, 0), None);
        assert_eq!(cast_range_limit(SkillId::S009, false, 1, 10), Some(Fix64::from_num(1400.0)));
        assert_eq!(cast_range_limit(SkillId::S012, false, 1, 10), Some(Fix64::from_num(1400.0)));
        assert_eq!(cast_range_limit(SkillId::S013, true, 1, 10), Some(Fix64::from_num(1200.0)));
        assert!(cast_range_limit(SkillId::S011, false, 1, 0).is_some());
    }

    #[test]
    fn point_target_clamps_too_close_instead_of_rejecting() {
        let mut caster = Caster::new();
        let def = DefTable::def(SkillId::Blink);
        // 目标紧贴自身：不再拒绝，而是钳制到最小施法距离后进入前摇
        let r = caster.try_cast(
            &def,
            1,
            Some(Vec2::new(Fix64::from_num(0.2), Fix64::ZERO)),
            Vec2::ZERO,
            Fix64::ONE,
        );
        assert!(r.is_ok(), "过近目标应被接受（钳制）而非拒绝");
        // 用一个全新的 Caster 验证“有效目标同样能施法”
        let mut caster2 = Caster::new();
        let r2 = caster2.try_cast(
            &def,
            1,
            Some(Vec2::new(Fix64::from_num(5.0), Fix64::ZERO)),
            Vec2::ZERO,
            Fix64::ONE,
        );
        assert!(r2.is_ok());
    }
}
