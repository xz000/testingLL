//! 本机设置（音量 / 静音）。
//!
//! **纯本地**：不进房间设置串（那是 `MatchConfig`，会同步给全房），
//! 也不进 `World` / 快照。以 `key=value` 文本持久化，避免为客户端引入 serde 依赖。

use std::path::{Path, PathBuf};

use crate::i18n::LangPref;

/// 本地设置。音量内部用 `0.0..=1.0`（UI 展示为 0–100）。
#[derive(Clone, Debug, PartialEq)]
pub struct LocalSettings {
    pub master_volume: f32,
    pub sfx_volume: f32,
    pub music_volume: f32,
    pub muted: bool,
    /// 语言偏好：`Auto`（跟随 Steam）默认；也可手动固定为某语言。
    pub lang: LangPref,
    /// 音效包选择：`builtin`（内置占位素材）或包 id（整包覆盖）。见 `audio_pack.rs`。
    pub sfx_pack: String,
    /// BGM 包选择：`off`（关闭）/ `builtin` / 包 id（单包内含分场景）。
    pub music_pack: String,
    /// 图标包选择：`none`（保持现状，纯文字）或包 id（逐键覆盖）。见 `icon_pack.rs`。
    pub icon_pack: String,
    /// 发布到创意工坊时是否**复用上次的物品 id**（更新而非新建）。默认开。
    pub workshop_reuse: bool,
    /// 发布可见性：`true`=公开（Public），`false`=私有（Private）。默认公开。
    pub workshop_public: bool,
    /// 包 id → 已发布的创意工坊物品 id（持久化为 `published.<id>=<fileid>` 行）。
    pub published: Vec<(String, u64)>,
    /// 发布目标：`auto`（音效包优先，否则 BGM 包）或某个**本地**包 id。
    pub publish_pack: String,
    /// **图标包**发布目标：`none`（不发布）或某个**本地**图标包 id。
    pub publish_icon_pack: String,
    /// 8 个技能槽的自定义按键（下标 = `CastKey::as_u32`，顺序 C/R/E/D/Y/T/F/G）。
    pub skill_keys: [char; 8],
    /// 停止移动 + 清空指令队列（默认 `S`）。
    pub key_stop: BindKey,
    /// 镜头回场地中心（默认 `Space`）。
    pub key_cam_center: BindKey,
    /// 镜头跳到自己（默认 `1`）。
    pub key_cam_self: BindKey,
    /// 镜头跟随自身开关（默认 `2`）。
    pub key_cam_follow: BindKey,
    /// 购买/升级（默认 `=`；`回车` 是全局确认键，另计）。
    pub key_buy: BindKey,
    /// 卖出/取消（默认 `退格`）。
    pub key_sell: BindKey,
    /// 静音（默认 `F10`）。
    pub key_mute: BindKey,
    /// R7：暂停/恢复（默认 `F9`）。
    pub key_pause: BindKey,
    /// 学习页技能形态切换（默认 `B`）。
    pub key_form_switch: BindKey,
    /// 商店三大类切换（默认 `B`/`N`/`M`）。
    pub key_shop_cat: [BindKey; 3],
    /// 训练场：靶子数量（1..=5，默认 3）。
    pub training_bots: u8,
    /// 训练场：靶子移动方式（默认漫游）。
    pub training_move: TrainingMove,
    /// 训练场：出界/岩浆掉血开关（默认开）。
    pub training_lava: bool,
    /// 训练场：缩圈开关（默认开）。
    pub training_shrink: bool,
    /// 训练场：障碍物开关（默认开）。
    pub training_obstacles: bool,
    /// 相机平移速度倍率（`0.25..=3.0`，默认 1.0）。作用于方向键平移与边缘滚屏。
    pub cam_pan_speed: f32,
    /// 窗口分辨率偏好（窗口化尺寸；渲染仍固定逻辑分辨率 + letterbox）。
    pub window_resolution: ResolutionPref,
    /// 全屏模式偏好（窗口化/无边框全屏/独占全屏）。
    pub fullscreen: FullscreenPref,
    /// 边缘滚屏：鼠标移至窗口边缘时持续平移相机（默认关；窗口化也会生效）。
    pub edge_scroll: bool,
    /// 归队会话有效期（主菜单「重新加入上一局」提示保留多久）。
    pub rejoin_window: RejoinWindow,
}

/// 技能键默认值（`CastKey::ALL` 顺序：C/R/E/D/Y/T/F/G）。
pub const DEFAULT_SKILL_KEYS: [char; 8] = ['c', 'r', 'e', 'd', 'y', 't', 'f', 'g'];

/// 可绑定的**命名键**白名单：字符无法表达、但确实需要可重映射的功能键。
///
/// `Esc`/`Q`/`Tab`/方向键/鼠标/`Shift` 属于**界面固定键**，不进白名单（见 `KEYBINDS_PLAN.md` §1.2）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NamedBind {
    Space,
    Enter,
    Delete,
    Backspace,
    F8,
    F9,
    F10,
    Home,
    End,
}

impl NamedBind {
    /// 全部命名键（改键捕获时逐一试探）。
    pub const ALL: [NamedBind; 9] = [
        NamedBind::Space,
        NamedBind::Enter,
        NamedBind::Delete,
        NamedBind::Backspace,
        NamedBind::F8,
        NamedBind::F9,
        NamedBind::F10,
        NamedBind::Home,
        NamedBind::End,
    ];

    /// 持久化代号（写入 `settings.txt`）。
    pub fn code(self) -> &'static str {
        match self {
            NamedBind::Space => "space",
            NamedBind::Enter => "enter",
            NamedBind::Delete => "delete",
            NamedBind::Backspace => "backspace",
            NamedBind::F8 => "f8",
            NamedBind::F9 => "f9",
            NamedBind::F10 => "f10",
            NamedBind::Home => "home",
            NamedBind::End => "end",
        }
    }

    /// 由持久化代号解析。
    pub fn parse(s: &str) -> Option<Self> {
        NamedBind::ALL
            .into_iter()
            .find(|n| n.code().eq_ignore_ascii_case(s.trim()))
    }

    /// 界面显示名（键帽文字，中英通用）。
    pub fn label(self) -> &'static str {
        match self {
            NamedBind::Space => "SPACE",
            NamedBind::Enter => "ENTER",
            NamedBind::Delete => "DELETE",
            NamedBind::Backspace => "BACKSPACE",
            NamedBind::F8 => "F8",
            NamedBind::F9 => "F9",
            NamedBind::F10 => "F10",
            NamedBind::Home => "HOME",
            NamedBind::End => "END",
        }
    }
}

/// 一个绑定值：字符键 / 命名键 / **未绑定**。
///
/// `Unbound` 只允许用于 `BindAction::can_unbind()` 为真的动作（技能槽与购买恒必绑）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BindKey {
    Char(char),
    Named(NamedBind),
    Unbound,
}

impl BindKey {
    /// 持久化代号（字符小写单字符；命名键见 `NamedBind::code`；未绑 = `none`）。
    pub fn code(self) -> String {
        match self {
            BindKey::Char(c) => c.to_ascii_lowercase().to_string(),
            BindKey::Named(n) => n.code().to_string(),
            BindKey::Unbound => "none".to_string(),
        }
    }

    /// 界面显示名（未绑在 UI 层会换成 i18n 文案，这里给个中性占位）。
    pub fn label(self) -> String {
        match self {
            BindKey::Char(c) => c.to_ascii_uppercase().to_string(),
            BindKey::Named(n) => n.label().to_string(),
            BindKey::Unbound => "—".to_string(),
        }
    }

    /// 是否已解除绑定。
    pub fn is_unbound(self) -> bool {
        matches!(self, BindKey::Unbound)
    }

    /// 由持久化代号解析（非法 → `None`；空串 → `None`，表示“保留默认”）。
    ///
    /// 注意：**空值不等于解绑**——空值继续按“保留默认”处理，以兼容旧存档；
    /// 解绑必须显式写 `none`。
    pub fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        if matches!(t.to_ascii_lowercase().as_str(), "none" | "off" | "unbound") {
            return Some(BindKey::Unbound);
        }
        if let Some(n) = NamedBind::parse(t) {
            return Some(BindKey::Named(n));
        }
        t.chars()
            .next()
            .filter(|c| LocalSettings::valid_bind_char(*c))
            .map(|c| BindKey::Char(c.to_ascii_lowercase()))
    }
}

/// 绑定的**作用域**：同域内键位唯一，跨域允许重叠（界面固定键永远优先）。
///
/// 学习期细分三个子域，因为同一个键在不同页签含义不同（例：`B` 在技能页=切形态、在商店页=第 1 类）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BindScope {
    /// 全局（任何界面都生效）。
    Global,
    /// 对战（施法、停止、镜头）。
    Battle,
    /// 学习期通用（购买/卖出，三个页签都可用）。
    Learn,
    /// 学习期·技能页（形态切换）。
    LearnSkill,
    /// 学习期·商店页（三大类切换）。
    LearnShop,
}

/// 可绑动作：8 技能槽 + 停止移动 + 镜头 3 项 + 购买 + 卖出 + 形态切换 + 商店 3 类 + 静音。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BindAction {
    Skill(usize),
    Stop,
    CamCenter,
    CamSelf,
    CamFollow,
    Buy,
    Sell,
    FormSwitch,
    ShopCat(usize),
    Mute,
    /// R7：暂停/恢复（仅对战内有意义）。
    Pause,
}

impl BindAction {
    /// 该动作的作用域（冲突判定按域划分）。
    pub fn scope(self) -> BindScope {
        match self {
            BindAction::Skill(_)
            | BindAction::Stop
            | BindAction::CamCenter
            | BindAction::CamSelf
            | BindAction::CamFollow
            | BindAction::Pause => BindScope::Battle,
            BindAction::Buy | BindAction::Sell => BindScope::Learn,
            BindAction::FormSwitch => BindScope::LearnSkill,
            BindAction::ShopCat(_) => BindScope::LearnShop,
            BindAction::Mute => BindScope::Global,
        }
    }

    /// 是否只能绑字符键（技能槽要在学习页用来选技能树，不支持命名键）。
    pub fn char_only(self) -> bool {
        matches!(self, BindAction::Skill(_))
    }

    /// 是否允许**解除绑定**。
    ///
    /// - 技能槽：不可 —— 技能只能靠键施放，且学习页用技能键选树（没键=该技能整局用不了）。
    /// - 购买/升级：不可 —— `=`/回车 是全局固定确认键，解绑了也还是能买，只会自相矛盾。
    /// - 其余（停止/镜头/卖出/静音/形态/商店分类）：可以。
    pub fn can_unbind(self) -> bool {
        !matches!(self, BindAction::Skill(_) | BindAction::Buy)
    }
}

/// 全部可绑动作（UI 列表顺序：技能 → 对战 → 镜头 → 学习期 → 系统）。
pub const BIND_ACTIONS: [BindAction; 20] = [
    BindAction::Skill(0),
    BindAction::Skill(1),
    BindAction::Skill(2),
    BindAction::Skill(3),
    BindAction::Skill(4),
    BindAction::Skill(5),
    BindAction::Skill(6),
    BindAction::Skill(7),
    BindAction::Stop,
    BindAction::CamCenter,
    BindAction::CamSelf,
    BindAction::CamFollow,
    BindAction::Pause,
    BindAction::Buy,
    BindAction::Sell,
    BindAction::FormSwitch,
    BindAction::ShopCat(0),
    BindAction::ShopCat(1),
    BindAction::ShopCat(2),
    BindAction::Mute,
];

/// 各动作默认键 —— **与改动前完全一致**，保证老玩家零迁移。
pub const DEFAULT_KEY_STOP: BindKey = BindKey::Char('s');
pub const DEFAULT_KEY_CAM_CENTER: BindKey = BindKey::Named(NamedBind::Space);
pub const DEFAULT_KEY_CAM_SELF: BindKey = BindKey::Char('1');
pub const DEFAULT_KEY_CAM_FOLLOW: BindKey = BindKey::Char('2');
pub const DEFAULT_KEY_BUY: BindKey = BindKey::Char('=');
pub const DEFAULT_KEY_SELL: BindKey = BindKey::Named(NamedBind::Backspace);
pub const DEFAULT_KEY_FORM_SWITCH: BindKey = BindKey::Char('b');
/// 商店三大类默认键（098c `B/N/M`）。
pub const DEFAULT_KEY_SHOP_CAT: [BindKey; 3] =
    [BindKey::Char('b'), BindKey::Char('n'), BindKey::Char('m')];
pub const DEFAULT_KEY_MUTE: BindKey = BindKey::Named(NamedBind::F10);
/// R7：暂停/恢复默认键（`F9`；避开 Steam 截图 `F12` 与现有功能键）。
pub const DEFAULT_KEY_PAUSE: BindKey = BindKey::Named(NamedBind::F9);

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            master_volume: 1.0,
            sfx_volume: 1.0,
            music_volume: 1.0,
            muted: false,
            lang: LangPref::Auto,
            sfx_pack: "builtin".to_string(),
            music_pack: "off".to_string(),
            icon_pack: "none".to_string(),
            workshop_reuse: true,
            workshop_public: true,
            published: Vec::new(),
            publish_pack: "auto".to_string(),
            publish_icon_pack: "none".to_string(),
            skill_keys: DEFAULT_SKILL_KEYS,
            key_stop: DEFAULT_KEY_STOP,
            key_cam_center: DEFAULT_KEY_CAM_CENTER,
            key_cam_self: DEFAULT_KEY_CAM_SELF,
            key_cam_follow: DEFAULT_KEY_CAM_FOLLOW,
            key_buy: DEFAULT_KEY_BUY,
            key_sell: DEFAULT_KEY_SELL,
            key_mute: DEFAULT_KEY_MUTE,
            key_pause: DEFAULT_KEY_PAUSE,
            key_form_switch: DEFAULT_KEY_FORM_SWITCH,
            key_shop_cat: DEFAULT_KEY_SHOP_CAT,
            training_bots: DEFAULT_TRAINING_BOTS,
            training_move: TrainingMove::Wander,
            training_lava: true,
            training_shrink: true,
            training_obstacles: true,
            cam_pan_speed: DEFAULT_CAM_PAN_SPEED,
            window_resolution: ResolutionPref::R1280x720,
            fullscreen: FullscreenPref::Windowed,
            edge_scroll: false,
            rejoin_window: RejoinWindow::H12,
        }
    }
}

fn clamp01(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

impl LocalSettings {
    /// 实际音效音量（含总音量与静音）。
    pub fn effective_sfx(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.master_volume * self.sfx_volume
        }
    }

    /// 实际音乐音量（含总音量与静音）。BGM 尚未接入，暂未使用。
    #[allow(dead_code)]
    pub fn effective_music(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.master_volume * self.music_volume
        }
    }

    /// 切换静音（`F10`）。返回切换后的状态。
    pub fn toggle_mute(&mut self) -> bool {
        self.muted = !self.muted;
        self.muted
    }

    /// 某包上次发布到的创意工坊物品 id（无则 `None`）。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    pub fn published_id(&self, pack_id: &str) -> Option<u64> {
        self.published.iter().find(|(k, _)| k == pack_id).map(|(_, v)| *v)
    }

    /// 记录某包已发布到的物品 id。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    pub fn set_published(&mut self, pack_id: &str, file_id: u64) {
        if let Some(e) = self.published.iter_mut().find(|(k, _)| k == pack_id) {
            e.1 = file_id;
        } else {
            self.published.push((pack_id.to_string(), file_id));
        }
    }

    /// 清除某包的发布记录（复用失败/想重建时）。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    pub fn clear_published(&mut self, pack_id: &str) {
        self.published.retain(|(k, _)| k != pack_id);
    }

    /// 某槽当前绑定键。
    pub fn skill_key(&self, idx: usize) -> char {
        self.skill_keys.get(idx).copied().unwrap_or('?')
    }

    /// 某可绑动作当前的键。
    pub fn bind_key(&self, a: BindAction) -> BindKey {
        match a {
            BindAction::Skill(i) => BindKey::Char(self.skill_key(i)),
            BindAction::Stop => self.key_stop,
            BindAction::CamCenter => self.key_cam_center,
            BindAction::CamSelf => self.key_cam_self,
            BindAction::CamFollow => self.key_cam_follow,
            BindAction::Buy => self.key_buy,
            BindAction::Sell => self.key_sell,
            BindAction::FormSwitch => self.key_form_switch,
            BindAction::ShopCat(i) => self.key_shop_cat.get(i).copied().unwrap_or(BindKey::Char('?')),
            BindAction::Mute => self.key_mute,
            BindAction::Pause => self.key_pause,
        }
    }

    /// 设置某可绑动作的键（技能槽只接受字符键；不可解绑的动作忽略 `Unbound`）。
    pub fn set_bind(&mut self, a: BindAction, k: BindKey) {
        if k.is_unbound() && !a.can_unbind() {
            return;
        }
        match a {
            BindAction::Skill(i) => {
                if let BindKey::Char(c) = k {
                    if i < self.skill_keys.len() {
                        self.skill_keys[i] = c.to_ascii_lowercase();
                    }
                }
            }
            BindAction::Stop => self.key_stop = k,
            BindAction::CamCenter => self.key_cam_center = k,
            BindAction::CamSelf => self.key_cam_self = k,
            BindAction::CamFollow => self.key_cam_follow = k,
            BindAction::Buy => self.key_buy = k,
            BindAction::Sell => self.key_sell = k,
            BindAction::FormSwitch => self.key_form_switch = k,
            BindAction::ShopCat(i) => {
                if let Some(slot) = self.key_shop_cat.get_mut(i) {
                    *slot = k;
                }
            }
            BindAction::Mute => self.key_mute = k,
            BindAction::Pause => self.key_pause = k,
        }
    }

    /// 该动作是否接受这个绑定值（技能槽不接受命名键；不可解绑的动作不接受 `Unbound`）。
    pub fn accepts(a: BindAction, k: BindKey) -> bool {
        match k {
            BindKey::Char(c) => Self::valid_bind_char(c),
            BindKey::Named(_) => !a.char_only(),
            BindKey::Unbound => a.can_unbind(),
        }
    }

    /// 若 `k` 已被**同一作用域**内的其它可绑动作占用，返回那个动作。
    ///
    /// 跨作用域允许重叠（例：对战的 `c` 与大厅的 `c` 互不影响），
    /// 界面**固定键**不在此表内（它们永远优先，见 `KEYBINDS_PLAN.md` §5）。
    pub fn bind_conflict(&self, a: BindAction, k: BindKey) -> Option<BindAction> {
        if k.is_unbound() {
            return None; // 未绑不占用任何键，自然不会冲突
        }
        let scope = a.scope();
        BIND_ACTIONS
            .iter()
            .copied()
            .find(|b| *b != a && b.scope() == scope && self.bind_key(*b) == k)
    }

    /// 该动作是否仍为默认绑定。
    pub fn is_default_bind(&self, a: BindAction) -> bool {
        let default = match a {
            BindAction::Skill(i) => {
                BindKey::Char(DEFAULT_SKILL_KEYS.get(i).copied().unwrap_or('?'))
            }
            BindAction::Stop => DEFAULT_KEY_STOP,
            BindAction::CamCenter => DEFAULT_KEY_CAM_CENTER,
            BindAction::CamSelf => DEFAULT_KEY_CAM_SELF,
            BindAction::CamFollow => DEFAULT_KEY_CAM_FOLLOW,
            BindAction::Buy => DEFAULT_KEY_BUY,
            BindAction::Sell => DEFAULT_KEY_SELL,
            BindAction::FormSwitch => DEFAULT_KEY_FORM_SWITCH,
            BindAction::ShopCat(i) => {
                DEFAULT_KEY_SHOP_CAT.get(i).copied().unwrap_or(BindKey::Char('?'))
            }
            BindAction::Mute => DEFAULT_KEY_MUTE,
            BindAction::Pause => DEFAULT_KEY_PAUSE,
        };
        self.bind_key(a) == default
    }

    /// 有多少个动作的绑定已改高默认值（用于「已自定义 N 项」概览）。
    pub fn non_default_binds(&self) -> usize {
        BIND_ACTIONS
            .iter()
            .filter(|a| !self.is_default_bind(**a))
            .count()
    }

    /// 恢复全部可绑键为默认。
    pub fn reset_binds(&mut self) {
        self.skill_keys = DEFAULT_SKILL_KEYS;
        self.key_stop = DEFAULT_KEY_STOP;
        self.key_cam_center = DEFAULT_KEY_CAM_CENTER;
        self.key_cam_self = DEFAULT_KEY_CAM_SELF;
        self.key_cam_follow = DEFAULT_KEY_CAM_FOLLOW;
        self.key_buy = DEFAULT_KEY_BUY;
        self.key_sell = DEFAULT_KEY_SELL;
        self.key_mute = DEFAULT_KEY_MUTE;
        self.key_pause = DEFAULT_KEY_PAUSE;
        self.key_form_switch = DEFAULT_KEY_FORM_SWITCH;
        self.key_shop_cat = DEFAULT_KEY_SHOP_CAT;
    }

    /// 键位是否合法：字母/数字，或几个常用符号（便于绑 `=`/`-` 等）。
    pub fn valid_bind_char(ch: char) -> bool {
        ch.is_ascii_alphanumeric() || matches!(ch, '=' | '-' | '[' | ']' | ';' | '\'' | ',' | '.' | '/')
    }
}

/// 训练场靶子的行为。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrainingMove {
    /// 不动（纯靶子）。
    Still,
    /// 场地内随机漫游（出界时目标点指向场内 → 会自己走回来）。
    Wander,
    /// 漫游并使用技能攻击玩家。
    Sparring,
}

impl TrainingMove {
    /// 持久化代号。
    pub fn code(self) -> &'static str {
        match self {
            TrainingMove::Still => "still",
            TrainingMove::Wander => "wander",
            TrainingMove::Sparring => "sparring",
        }
    }

    /// 由代号解析（未知 → 默认漫游）。
    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "still" | "static" | "0" => TrainingMove::Still,
            "sparring" => TrainingMove::Sparring,
            _ => TrainingMove::Wander,
        }
    }

    /// 向左或向右循环切换选项。
    pub fn cycle(self, delta: i32) -> Self {
        let modes = [Self::Still, Self::Wander, Self::Sparring];
        let index = match self {
            Self::Still => 0,
            Self::Wander => 1,
            Self::Sparring => 2,
        };
        modes[(index + delta.signum()).rem_euclid(modes.len() as i32) as usize]
    }
}

/// 训练场靶子数量的合法范围。
pub const TRAINING_BOTS_MIN: u8 = 1;
pub const TRAINING_BOTS_MAX: u8 = 5;
/// 训练场默认靶子数。
pub const DEFAULT_TRAINING_BOTS: u8 = 3;

/// 相机平移速度倍率的合法范围与默认值。
pub const CAM_PAN_SPEED_MIN: f32 = 0.25;
pub const CAM_PAN_SPEED_MAX: f32 = 3.0;
pub const DEFAULT_CAM_PAN_SPEED: f32 = 1.0;

/// 夹紧相机平移速度倍率（`NaN` → 默认）。
pub fn clamp_cam_pan_speed(v: f32) -> f32 {
    if v.is_nan() {
        DEFAULT_CAM_PAN_SPEED
    } else {
        v.clamp(CAM_PAN_SPEED_MIN, CAM_PAN_SPEED_MAX)
    }
}

/// 归队会话有效期：主菜单「重新加入上一局」提示保留多久。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RejoinWindow {
    H2,
    H12,
    H24,
    /// 不限（仍以"重进大厅是否成功"为真正判定）。
    Unlimited,
}

impl RejoinWindow {
    /// 持久化代号。
    pub fn code(self) -> &'static str {
        match self {
            RejoinWindow::H2 => "2h",
            RejoinWindow::H12 => "12h",
            RejoinWindow::H24 => "24h",
            RejoinWindow::Unlimited => "unlimited",
        }
    }

    /// 由代号解析（未知 → 默认 12h）。
    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "2h" | "2" => RejoinWindow::H2,
            "24h" | "24" => RejoinWindow::H24,
            "unlimited" | "inf" | "none" | "0" => RejoinWindow::Unlimited,
            _ => RejoinWindow::H12,
        }
    }

    /// 有效秒数；`None` = 不限。（仅 Steam 的启动过滤用；非 Steam 构建允许未使用。）
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    pub fn secs(self) -> Option<u64> {
        match self {
            RejoinWindow::H2 => Some(2 * 3600),
            RejoinWindow::H12 => Some(12 * 3600),
            RejoinWindow::H24 => Some(24 * 3600),
            RejoinWindow::Unlimited => None,
        }
    }

    /// 下一个选项（UI 左右切换用，循环）。
    pub fn next(self) -> Self {
        match self {
            RejoinWindow::H2 => RejoinWindow::H12,
            RejoinWindow::H12 => RejoinWindow::H24,
            RejoinWindow::H24 => RejoinWindow::Unlimited,
            RejoinWindow::Unlimited => RejoinWindow::H2,
        }
    }
}

/// 全屏模式偏好。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum FullscreenPref {
    /// 窗口化（默认）。
    Windowed,
    /// 无边框全屏（`FullscreenType::Desktop`；跟随显示器，多显示器友好）。
    Borderless,
    /// 独占全屏（`FullscreenType::True`；需显示器支持该 video mode）。
    Exclusive,
}

impl FullscreenPref {
    /// 持久化代号。
    pub fn code(self) -> &'static str {
        match self {
            FullscreenPref::Windowed => "windowed",
            FullscreenPref::Borderless => "borderless",
            FullscreenPref::Exclusive => "exclusive",
        }
    }

    /// 由代号解析（未知 → 窗口化）。
    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "borderless" | "desktop" | "fullscreen" => FullscreenPref::Borderless,
            "exclusive" | "true" => FullscreenPref::Exclusive,
            _ => FullscreenPref::Windowed,
        }
    }

    /// 下一个选项（UI 左右切换用，循环）。
    pub fn next(self) -> Self {
        match self {
            FullscreenPref::Windowed => FullscreenPref::Borderless,
            FullscreenPref::Borderless => FullscreenPref::Exclusive,
            FullscreenPref::Exclusive => FullscreenPref::Windowed,
        }
    }

    /// 是否为全屏（非窗口化）。
    pub fn is_fullscreen(self) -> bool {
        !matches!(self, FullscreenPref::Windowed)
    }
}

/// 窗口分辨率偏好（窗口化时的窗口尺寸；渲染仍固定逻辑分辨率 + letterbox）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ResolutionPref {
    R1280x720,
    R1600x900,
    R1920x1080,
    /// 按显示器尺寸自动选一个不超出的 16:9 尺寸。
    Adaptive,
}

impl ResolutionPref {
    /// 持久化代号。
    pub fn code(self) -> &'static str {
        match self {
            ResolutionPref::R1280x720 => "1280x720",
            ResolutionPref::R1600x900 => "1600x900",
            ResolutionPref::R1920x1080 => "1920x1080",
            ResolutionPref::Adaptive => "auto",
        }
    }

    /// 由代号解析（未知 → 默认 1280×720）。
    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "1920x1080" | "1080p" => ResolutionPref::R1920x1080,
            "1600x900" => ResolutionPref::R1600x900,
            "auto" | "adaptive" => ResolutionPref::Adaptive,
            _ => ResolutionPref::R1280x720,
        }
    }

    /// 固定档窗口尺寸；`Adaptive` → `None`（运行时按显示器算）。
    pub fn fixed_dimensions(self) -> Option<(f32, f32)> {
        match self {
            ResolutionPref::R1280x720 => Some((1280.0, 720.0)),
            ResolutionPref::R1600x900 => Some((1600.0, 900.0)),
            ResolutionPref::R1920x1080 => Some((1920.0, 1080.0)),
            ResolutionPref::Adaptive => None,
        }
    }

    /// 下一个选项（UI 左右切换用，循环）。
    pub fn next(self) -> Self {
        match self {
            ResolutionPref::R1280x720 => ResolutionPref::R1600x900,
            ResolutionPref::R1600x900 => ResolutionPref::R1920x1080,
            ResolutionPref::R1920x1080 => ResolutionPref::Adaptive,
            ResolutionPref::Adaptive => ResolutionPref::R1280x720,
        }
    }
}

/// 由显示器（逻辑）尺寸算一个「自适应」窗口尺寸：保持 16:9、不超过显示器、高度留少量边距。
pub fn adaptive_window_size(mon_w: f32, mon_h: f32) -> (f32, f32) {
    let mon_w = if mon_w.is_finite() && mon_w > 0.0 { mon_w } else { 1280.0 };
    let mon_h = if mon_h.is_finite() && mon_h > 0.0 { mon_h } else { 720.0 };
    // 宽度铺满，但高度不超过显示器 92%（留给标题栏/任务栏），再约束回 16:9。
    let h = (mon_w * 9.0 / 16.0).min(mon_h * 0.92);
    let w = h * 16.0 / 9.0;
    (w.round().max(320.0), h.round().max(180.0))
}

/// 解析 `key=value` 文本；未知键 / 非法值忽略，缺失项用默认。
pub fn parse(text: &str) -> LocalSettings {
    let mut s = LocalSettings::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "master_volume" => {
                if let Ok(x) = v.parse::<f32>() {
                    s.master_volume = clamp01(x);
                }
            }
            "sfx_volume" => {
                if let Ok(x) = v.parse::<f32>() {
                    s.sfx_volume = clamp01(x);
                }
            }
            "music_volume" => {
                if let Ok(x) = v.parse::<f32>() {
                    s.music_volume = clamp01(x);
                }
            }
            "muted" => {
                s.muted = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "lang" => {
                s.lang = LangPref::from_code(v);
            }
            "sfx_pack" => s.sfx_pack = v.to_string(),
            "music_pack" => s.music_pack = v.to_string(),
            "icon_pack" => s.icon_pack = v.to_string(),
            "publish_pack" => s.publish_pack = v.to_string(),
            "publish_icon_pack" => s.publish_icon_pack = v.to_string(),
            "key_stop" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_stop = k;
                }
            }
            "key_cam_center" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_cam_center = k;
                }
            }
            "key_cam_self" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_cam_self = k;
                }
            }
            "key_cam_follow" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_cam_follow = k;
                }
            }
            "key_buy" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_buy = k;
                }
            }
            "key_sell" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_sell = k;
                }
            }
            "key_mute" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_mute = k;
                }
            }
            "key_pause" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_pause = k;
                }
            }
            "key_form_switch" => {
                if let Some(k) = BindKey::parse(v) {
                    s.key_form_switch = k;
                }
            }
            "key_shop_cat" => {
                // 三个逗号分隔（如 `b,n,m`），非法/缺项保留默认。
                let mut it = v.split(',').map(|t| t.trim());
                for slot in s.key_shop_cat.iter_mut() {
                    match it.next().and_then(BindKey::parse) {
                        Some(k) => *slot = k,
                        None => break,
                    }
                }
            }
            "training_bots" => {
                if let Ok(n) = v.parse::<u8>() {
                    s.training_bots = n.clamp(TRAINING_BOTS_MIN, TRAINING_BOTS_MAX);
                }
            }
            "training_move" => s.training_move = TrainingMove::from_code(v),
            "training_lava" => {
                s.training_lava = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "training_shrink" => {
                s.training_shrink = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "training_obstacles" => {
                s.training_obstacles = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "cam_pan_speed" => {
                if let Ok(x) = v.parse::<f32>() {
                    s.cam_pan_speed = clamp_cam_pan_speed(x);
                }
            }
            "window_resolution" => s.window_resolution = ResolutionPref::from_code(v),
            "fullscreen" => s.fullscreen = FullscreenPref::from_code(v),
            "edge_scroll" => {
                s.edge_scroll = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "rejoin_window" => s.rejoin_window = RejoinWindow::from_code(v),
            "skill_keys" => {
                let mut it = v.split(',').map(|t| t.trim());
                for slot in s.skill_keys.iter_mut() {
                    if let Some(t) = it.next() {
                        if let Some(c) = t.chars().next().filter(|c| LocalSettings::valid_bind_char(*c)) {
                            *slot = c.to_ascii_lowercase();
                        }
                    }
                }
            }
            "workshop_reuse" => {
                s.workshop_reuse = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            "workshop_public" => {
                s.workshop_public = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
            k if k.starts_with("published.") => {
                if let Ok(id) = v.parse::<u64>() {
                    s.published.push((k["published.".len()..].to_string(), id));
                }
            }
            _ => {}
        }
    }
    s
}

/// 序列化为 `key=value` 文本（固定行序，便于人读/手改）。
pub fn serialize(s: &LocalSettings) -> String {
    let mut out = format!(
        "master_volume={}\nsfx_volume={}\nmusic_volume={}\nmuted={}\nlang={}\nsfx_pack={}\nmusic_pack={}\nicon_pack={}\nworkshop_reuse={}\nworkshop_public={}\npublish_pack={}\npublish_icon_pack={}\nskill_keys={}\nkey_stop={}\nkey_cam_center={}\nkey_cam_self={}\nkey_cam_follow={}\nkey_buy={}\nkey_sell={}\nkey_mute={}\nkey_pause={}\nkey_form_switch={}\nkey_shop_cat={}\n",
        s.master_volume,
        s.sfx_volume,
        s.music_volume,
        if s.muted { 1 } else { 0 },
        s.lang.code(),
        s.sfx_pack,
        s.music_pack,
        s.icon_pack,
        if s.workshop_reuse { 1 } else { 0 },
        if s.workshop_public { 1 } else { 0 },
        s.publish_pack,
        s.publish_icon_pack,
        s.skill_keys.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(","),
        s.key_stop.code(),
        s.key_cam_center.code(),
        s.key_cam_self.code(),
        s.key_cam_follow.code(),
        s.key_buy.code(),
        s.key_sell.code(),
        s.key_mute.code(),
        s.key_pause.code(),
        s.key_form_switch.code(),
        s.key_shop_cat.iter().map(|k| k.code()).collect::<Vec<_>>().join(",")
    );
    out.push_str(&format!(
        "training_bots={}\ntraining_move={}\ntraining_lava={}\ntraining_shrink={}\ntraining_obstacles={}\ncam_pan_speed={}\nwindow_resolution={}\nfullscreen={}\nedge_scroll={}\nrejoin_window={}\n",
        s.training_bots,
        s.training_move.code(),
        if s.training_lava { 1 } else { 0 },
        if s.training_shrink { 1 } else { 0 },
        if s.training_obstacles { 1 } else { 0 },
        s.cam_pan_speed,
        s.window_resolution.code(),
        s.fullscreen.code(),
        if s.edge_scroll { 1 } else { 0 },
        s.rejoin_window.code()
    ));
    for (id, fid) in &s.published {
        out.push_str(&format!("published.{id}={fid}\n"));
    }
    out
}

/// 默认存储路径：`%APPDATA%/warlock_brawl/settings.txt`，取不到则退回当前目录。
pub fn default_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("warlock_brawl").join("settings.txt");
    }
    PathBuf::from("settings.txt")
}

/// 读取；文件不存在或读取失败 → 默认值。
pub fn load(path: &Path) -> LocalSettings {
    match std::fs::read_to_string(path) {
        Ok(t) => parse(&t),
        Err(_) => LocalSettings::default(),
    }
}

/// 写入；失败只记一行日志（不影响游戏）。
pub fn save(path: &Path, s: &LocalSettings) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, serialize(s)) {
        eprintln!("[settings] 保存失败（忽略）：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_full_volume_unmuted() {
        let s = LocalSettings::default();
        assert_eq!(s.master_volume, 1.0);
        assert_eq!(s.sfx_volume, 1.0);
        assert_eq!(s.music_volume, 1.0);
        assert!(!s.muted);
    }

    #[test]
    fn roundtrip_preserves_values() {
        let s = LocalSettings {
            master_volume: 0.5,
            sfx_volume: 0.25,
            music_volume: 0.0,
            muted: true,
            lang: LangPref::Fixed(crate::i18n::Lang::En),
            sfx_pack: "MyPack".to_string(),
            music_pack: "BigMusic".to_string(),
            icon_pack: "NeonIcons".to_string(),
            workshop_reuse: false,
            workshop_public: false,
            published: vec![("MyPack".to_string(), 42), ("Other".to_string(), 7)],
            publish_pack: "MyPack".to_string(),
            publish_icon_pack: "IconPack".to_string(),
            skill_keys: ['q', 'w', 'e', 'r', 'a', 's', 'd', 'f'],
            key_stop: BindKey::Char('x'),
            key_cam_center: BindKey::Named(NamedBind::Home),
            key_cam_self: BindKey::Char('3'),
            key_cam_follow: BindKey::Char('4'),
            key_buy: BindKey::Char('='),
            key_sell: BindKey::Named(NamedBind::Delete),
            key_mute: BindKey::Char('m'),
            key_pause: BindKey::Named(NamedBind::F8),
            key_form_switch: BindKey::Char('v'),
            key_shop_cat: [BindKey::Char('n'), BindKey::Named(NamedBind::Enter), BindKey::Char('q')],
            training_bots: 4,
            training_move: TrainingMove::Still,
            training_lava: false,
            training_shrink: false,
            training_obstacles: true,
            cam_pan_speed: 2.5,
            window_resolution: ResolutionPref::R1600x900,
            fullscreen: FullscreenPref::Borderless,
            edge_scroll: true,
            rejoin_window: RejoinWindow::H24,
        };
        let back = parse(&serialize(&s));
        assert_eq!(back, s);
    }

    #[test]
    fn skill_keys_parse_validate_and_conflict() {
        // 默认：与改动前一致（老玩家零迁移）。
        let d = LocalSettings::default();
        assert_eq!(d.skill_key(0), 'c');
        assert_eq!(d.skill_key(7), 'g');
        assert_eq!(d.bind_key(BindAction::Stop), BindKey::Char('s'));
        assert_eq!(d.bind_key(BindAction::CamCenter), BindKey::Named(NamedBind::Space));
        assert_eq!(d.bind_key(BindAction::CamSelf), BindKey::Char('1'));
        assert_eq!(d.bind_key(BindAction::CamFollow), BindKey::Char('2'));
        assert_eq!(d.bind_key(BindAction::Buy), BindKey::Char('='));
        assert_eq!(d.bind_key(BindAction::Sell), BindKey::Named(NamedBind::Backspace));
        assert_eq!(d.bind_key(BindAction::Mute), BindKey::Named(NamedBind::F10));
        assert_eq!(d.bind_key(BindAction::FormSwitch), BindKey::Char('b'));
        assert_eq!(d.bind_key(BindAction::ShopCat(0)), BindKey::Char('b'));
        assert_eq!(d.bind_key(BindAction::ShopCat(1)), BindKey::Char('n'));
        assert_eq!(d.bind_key(BindAction::ShopCat(2)), BindKey::Char('m'));
        // 非法字符 / 缺项 → 对应槽/字段保持默认
        let s = parse("skill_keys=q,1,@,x\nkey_sell=k\nkey_buy=@\nkey_stop=space\n");
        assert_eq!(s.skill_key(0), 'q');
        assert_eq!(s.skill_key(1), '1');
        assert_eq!(s.skill_key(2), 'e', "非法字符 @ → 该槽保持默认");
        assert_eq!(s.skill_key(3), 'x');
        assert_eq!(s.skill_key(4), 'y', "缺项 → 默认");
        assert_eq!(s.bind_key(BindAction::Sell), BindKey::Char('k'));
        assert_eq!(s.bind_key(BindAction::Buy), BindKey::Char('='), "非法 key_buy 回退默认 =");
        assert_eq!(s.bind_key(BindAction::Stop), BindKey::Named(NamedBind::Space), "命名键可作绑定值");
        // 冲突：**同作用域**内唯一，跨作用域允许重叠
        let mut s = LocalSettings::default();
        s.set_bind(BindAction::Skill(0), BindKey::Char('k'));
        assert_eq!(
            s.bind_conflict(BindAction::Skill(1), BindKey::Char('k')),
            Some(BindAction::Skill(0))
        );
        assert_eq!(s.bind_conflict(BindAction::Skill(0), BindKey::Char('k')), None, "自己不算冲突");
        assert_eq!(
            s.bind_conflict(BindAction::Sell, BindKey::Char('=')),
            Some(BindAction::Buy),
            "与购买键冲突（同为 Learn 域）"
        );
        assert_eq!(
            s.bind_conflict(BindAction::Stop, BindKey::Char('k')),
            Some(BindAction::Skill(0)),
            "技能与停止同属 Battle 域 → 冲突"
        );
        assert_eq!(
            s.bind_conflict(BindAction::Mute, BindKey::Char('c')),
            None,
            "静音是 Global 域 → 跨域不冲突"
        );
        assert_eq!(
            s.bind_conflict(BindAction::Buy, BindKey::Char('c')),
            None,
            "购买是 Learn 域 → 跨域不冲突"
        );
        // 学习期子域：`B` 在技能页=切形态、商店页=第 1 类 → **不冲突**（不同子域）
        assert_eq!(
            s.bind_conflict(BindAction::FormSwitch, BindKey::Char('b')),
            None,
            "形态切换（LearnSkill）与商店分类（LearnShop）是不同子域"
        );
        assert_eq!(
            s.bind_conflict(BindAction::ShopCat(0), BindKey::Char('n')),
            Some(BindAction::ShopCat(1)),
            "同一商店子域内仍要唯一"
        );
        assert!(LocalSettings::valid_bind_char('a') && LocalSettings::valid_bind_char('7'));
        assert!(LocalSettings::valid_bind_char('=') && LocalSettings::valid_bind_char('-'));
        assert!(!LocalSettings::valid_bind_char('@') && !LocalSettings::valid_bind_char(' '));
        // 技能槽不接受命名键；其它动作可以
        assert!(!LocalSettings::accepts(BindAction::Skill(0), BindKey::Named(NamedBind::Space)));
        assert!(LocalSettings::accepts(BindAction::CamCenter, BindKey::Named(NamedBind::Space)));
        // 解绑：技能/购买不可，其余可以
        assert!(!BindAction::Skill(0).can_unbind() && !BindAction::Buy.can_unbind());
        assert!(BindAction::Stop.can_unbind() && BindAction::Sell.can_unbind());
        assert!(!LocalSettings::accepts(BindAction::Skill(0), BindKey::Unbound));
        assert!(!LocalSettings::accepts(BindAction::Buy, BindKey::Unbound));
        assert!(LocalSettings::accepts(BindAction::Sell, BindKey::Unbound));
        let mut u = LocalSettings::default();
        u.set_bind(BindAction::Skill(0), BindKey::Unbound); // 无效应被忽略
        assert_eq!(u.bind_key(BindAction::Skill(0)), BindKey::Char('c'));
        u.set_bind(BindAction::Sell, BindKey::Unbound);
        assert_eq!(u.bind_key(BindAction::Sell), BindKey::Unbound);
        // 未绑不占用键 → 不冲突，也不计入“占用”
        assert_eq!(u.bind_conflict(BindAction::Buy, BindKey::Unbound), None);
        assert_eq!(
            u.bind_conflict(BindAction::Sell, BindKey::Char('=')),
            Some(BindAction::Buy),
            "解绑后与购买键的冲突仍按当前绑定算"
        );
        // 重置
        s.reset_binds();
        assert_eq!(s.skill_keys, DEFAULT_SKILL_KEYS);
        assert_eq!(s.bind_key(BindAction::Buy), BindKey::Char('='));
        assert_eq!(s.bind_key(BindAction::Sell), DEFAULT_KEY_SELL);
        assert_eq!(s.bind_key(BindAction::Mute), DEFAULT_KEY_MUTE);
        assert_eq!(s.bind_key(BindAction::Stop), DEFAULT_KEY_STOP);
        assert_eq!(s.bind_key(BindAction::FormSwitch), DEFAULT_KEY_FORM_SWITCH);
        assert_eq!(s.key_shop_cat, DEFAULT_KEY_SHOP_CAT);
    }

    #[test]
    fn legacy_settings_without_new_keys_keeps_defaults() {
        // 旧版本 settings.txt（无 key_stop/key_cam_* 行，且 key_sell/key_mute 为空）
        let old = "master_volume=0.5\nskill_keys=q,w,e,r,a,s,d,f\nkey_buy=\nkey_sell=\nkey_mute=\n";
        let s = parse(old);
        assert_eq!(s.bind_key(BindAction::Buy), BindKey::Char('='), "空 key_buy → 默认 =");
        assert_eq!(s.bind_key(BindAction::Sell), DEFAULT_KEY_SELL, "空 key_sell → 默认退格");
        assert_eq!(s.bind_key(BindAction::Mute), DEFAULT_KEY_MUTE, "空 key_mute → 默认 F10");
        assert_eq!(s.bind_key(BindAction::Stop), DEFAULT_KEY_STOP, "缺行 → 默认 S");
        assert_eq!(s.bind_key(BindAction::CamCenter), DEFAULT_KEY_CAM_CENTER);
        assert_eq!(s.bind_key(BindAction::FormSwitch), DEFAULT_KEY_FORM_SWITCH, "缺行 → 默认 B");
        assert_eq!(s.key_shop_cat, DEFAULT_KEY_SHOP_CAT, "缺行 → 默认 B/N/M");
        assert_eq!(s.skill_key(0), 'q', "旧技能键仍应保留");
        assert_eq!(s.cam_pan_speed, DEFAULT_CAM_PAN_SPEED, "缺行 → 默认 1.0");
        assert_eq!(s.window_resolution, ResolutionPref::R1280x720, "缺行 → 默认 1280×720");
        assert_eq!(s.fullscreen, FullscreenPref::Windowed, "缺行 → 默认窗口化");
        assert!(!s.edge_scroll, "缺行 → 默认关");
        assert_eq!(s.rejoin_window, RejoinWindow::H12, "缺行 → 默认 12h");
    }

    #[test]
    fn rejoin_window_parse_cycle_secs_and_roundtrip() {
        assert_eq!(LocalSettings::default().rejoin_window, RejoinWindow::H12);
        assert_eq!(parse("rejoin_window=2h\n").rejoin_window, RejoinWindow::H2);
        assert_eq!(parse("rejoin_window=24h\n").rejoin_window, RejoinWindow::H24);
        assert_eq!(parse("rejoin_window=unlimited\n").rejoin_window, RejoinWindow::Unlimited);
        assert_eq!(parse("rejoin_window=junk\n").rejoin_window, RejoinWindow::H12, "非法→默认");
        // 循环顺序
        assert_eq!(RejoinWindow::H2.next(), RejoinWindow::H12);
        assert_eq!(RejoinWindow::H24.next(), RejoinWindow::Unlimited);
        assert_eq!(RejoinWindow::Unlimited.next(), RejoinWindow::H2);
        // 秒数
        assert_eq!(RejoinWindow::H2.secs(), Some(2 * 3600));
        assert_eq!(RejoinWindow::H12.secs(), Some(12 * 3600));
        assert_eq!(RejoinWindow::H24.secs(), Some(24 * 3600));
        assert_eq!(RejoinWindow::Unlimited.secs(), None);
        // roundtrip
        let back = parse(&serialize(&parse("rejoin_window=2h\n")));
        assert_eq!(back.rejoin_window, RejoinWindow::H2);
    }

    #[test]
    fn edge_scroll_parses_and_roundtrips() {
        assert!(!LocalSettings::default().edge_scroll);
        assert!(parse("edge_scroll=1\n").edge_scroll);
        assert!(parse("edge_scroll=on\n").edge_scroll);
        assert!(!parse("edge_scroll=0\n").edge_scroll);
        assert!(!parse("edge_scroll=junk\n").edge_scroll);
        let back = parse(&serialize(&parse("edge_scroll=yes\n")));
        assert!(back.edge_scroll);
    }

    #[test]
    fn fullscreen_pref_parse_cycle_and_roundtrip() {
        let d = LocalSettings::default();
        assert_eq!(d.fullscreen, FullscreenPref::Windowed);
        assert_eq!(parse("fullscreen=borderless\n").fullscreen, FullscreenPref::Borderless);
        assert_eq!(parse("fullscreen=exclusive\n").fullscreen, FullscreenPref::Exclusive);
        assert_eq!(parse("fullscreen=junk\n").fullscreen, FullscreenPref::Windowed);
        // 循环顺序
        assert_eq!(FullscreenPref::Windowed.next(), FullscreenPref::Borderless);
        assert_eq!(FullscreenPref::Borderless.next(), FullscreenPref::Exclusive);
        assert_eq!(FullscreenPref::Exclusive.next(), FullscreenPref::Windowed);
        assert!(!FullscreenPref::Windowed.is_fullscreen());
        assert!(FullscreenPref::Borderless.is_fullscreen());
        assert!(FullscreenPref::Exclusive.is_fullscreen());
        // roundtrip
        let back = parse(&serialize(&parse("fullscreen=exclusive\n")));
        assert_eq!(back.fullscreen, FullscreenPref::Exclusive);
    }

    #[test]
    fn resolution_pref_parse_cycle_and_adaptive_size() {
        let d = LocalSettings::default();
        assert_eq!(d.window_resolution, ResolutionPref::R1280x720);
        assert_eq!(parse("window_resolution=1920x1080\n").window_resolution, ResolutionPref::R1920x1080);
        assert_eq!(parse("window_resolution=auto\n").window_resolution, ResolutionPref::Adaptive);
        assert_eq!(parse("window_resolution=junk\n").window_resolution, ResolutionPref::R1280x720);
        // 循环顺序
        assert_eq!(ResolutionPref::R1280x720.next(), ResolutionPref::R1600x900);
        assert_eq!(ResolutionPref::R1920x1080.next(), ResolutionPref::Adaptive);
        assert_eq!(ResolutionPref::Adaptive.next(), ResolutionPref::R1280x720);
        // 固定档尺寸
        assert_eq!(ResolutionPref::R1600x900.fixed_dimensions(), Some((1600.0, 900.0)));
        assert_eq!(ResolutionPref::Adaptive.fixed_dimensions(), None);
        // roundtrip
        let back = parse(&serialize(&parse("window_resolution=auto\n")));
        assert_eq!(back.window_resolution, ResolutionPref::Adaptive);
        // 自适应尺寸：16:9、不超显示器、高度留边距
        assert_eq!(adaptive_window_size(2560.0, 1600.0), (2560.0, 1440.0));
        assert_eq!(adaptive_window_size(1920.0, 1080.0), (1766.0, 994.0));
        // 非法显示器尺寸 → 回退到 1280×720 基准
        assert_eq!(adaptive_window_size(0.0, f32::NAN), (1178.0, 662.0));
    }

    #[test]
    fn unbind_serialization_uses_none_sentinel() {
        // 解绑必须显式写 `none`（空值仍 = “保留默认”，旧档零迁移）
        let s = parse("key_sell=none\nkey_stop=off\nkey_mute=unbound\n");
        assert_eq!(s.bind_key(BindAction::Sell), BindKey::Unbound);
        assert_eq!(s.bind_key(BindAction::Stop), BindKey::Unbound);
        assert_eq!(s.bind_key(BindAction::Mute), BindKey::Unbound);
        // roundtrip：解绑态能被序列化再读回
        let back = parse(&serialize(&s));
        assert_eq!(back.bind_key(BindAction::Sell), BindKey::Unbound);
        assert_eq!(back.bind_key(BindAction::Stop), BindKey::Unbound);
        // 空值不是解绑
        let d = parse("key_sell=\nkey_stop=\n");
        assert_eq!(d.bind_key(BindAction::Sell), DEFAULT_KEY_SELL);
        assert_eq!(d.bind_key(BindAction::Stop), DEFAULT_KEY_STOP);
        // 解绑计作“已自定义”（与默认不同）
        let mut u = LocalSettings::default();
        u.set_bind(BindAction::Mute, BindKey::Unbound);
        assert_eq!(u.non_default_binds(), 1);
        assert_eq!(BindKey::Unbound.code(), "none");
    }

    #[test]
    fn non_default_binds_counts_changes() {
        let mut s = LocalSettings::default();
        assert_eq!(s.non_default_binds(), 0, "全默认应计 0");
        assert!(s.is_default_bind(BindAction::Stop));
        s.set_bind(BindAction::Stop, BindKey::Char('x'));
        assert_eq!(s.non_default_binds(), 1);
        assert!(!s.is_default_bind(BindAction::Stop));
        s.set_bind(BindAction::Skill(3), BindKey::Char('j'));
        assert_eq!(s.non_default_binds(), 2);
        s.reset_binds();
        assert_eq!(s.non_default_binds(), 0, "重置后应回到 0");
    }

    #[test]
    fn shop_cat_parses_comma_list() {
        let s = parse("key_shop_cat=1,space,x\n");
        assert_eq!(s.key_shop_cat[0], BindKey::Char('1'));
        assert_eq!(s.key_shop_cat[1], BindKey::Named(NamedBind::Space));
        assert_eq!(s.key_shop_cat[2], BindKey::Char('x'));
        // 非法项 → 该项保留默认（`@` 非法 → 第 2 项仍是默认 n）
        let s = parse("key_shop_cat=q,@\n");
        assert_eq!(s.key_shop_cat[0], BindKey::Char('q'));
        assert_eq!(s.key_shop_cat[1], DEFAULT_KEY_SHOP_CAT[1]);
        assert_eq!(s.key_shop_cat[2], DEFAULT_KEY_SHOP_CAT[2]);
    }

    #[test]
    fn training_settings_parse_clamp_and_roundtrip() {
        let d = LocalSettings::default();
        assert_eq!(d.training_bots, DEFAULT_TRAINING_BOTS);
        assert!(d.training_lava && d.training_shrink && d.training_obstacles, "training toggles default on");
        assert_eq!(d.training_move, TrainingMove::Wander, "默认漫游");
        // 超范围夹紧
        assert_eq!(parse("training_bots=9\n").training_bots, TRAINING_BOTS_MAX);
        assert_eq!(parse("training_bots=0\n").training_bots, TRAINING_BOTS_MIN);
        assert_eq!(parse("training_bots=abc\n").training_bots, DEFAULT_TRAINING_BOTS, "非法值→默认");
        assert_eq!(parse("training_bots=2\n").training_bots, 2);
        // 移动方式
        assert_eq!(parse("training_move=still\n").training_move, TrainingMove::Still);
        assert_eq!(parse("training_move=wander\n").training_move, TrainingMove::Wander);
        assert_eq!(parse("training_move=\n").training_move, TrainingMove::Wander);
        assert!(!parse("training_lava=0\n").training_lava);
        assert!(!parse("training_shrink=off\n").training_shrink);
        assert!(!parse("training_obstacles=false\n").training_obstacles);
        assert!(parse("training_lava=on\ntraining_shrink=1\ntraining_obstacles=yes\n").training_obstacles);
        assert_eq!(TrainingMove::Still.cycle(1), TrainingMove::Wander);
        assert_eq!(TrainingMove::Wander.cycle(1), TrainingMove::Sparring);
        assert_eq!(TrainingMove::Sparring.cycle(-1), TrainingMove::Wander);
        assert_eq!(TrainingMove::Still.cycle(-1), TrainingMove::Sparring);
        let sparring = parse("training_move=sparring\n");
        assert_eq!(parse(&serialize(&sparring)).training_move, TrainingMove::Sparring);
        // roundtrip
        let s = parse("training_bots=5\ntraining_move=still\ntraining_lava=0\ntraining_shrink=0\ntraining_obstacles=0\n");
        let back = parse(&serialize(&s));
        assert_eq!(back.training_bots, 5);
        assert_eq!(back.training_move, TrainingMove::Still);
        assert!(!back.training_lava && !back.training_shrink && !back.training_obstacles);
        // 旧档（无这两行）→ 默认
        let old = parse("master_volume=0.5\n");
        assert_eq!(old.training_bots, DEFAULT_TRAINING_BOTS);
        assert_eq!(old.training_move, TrainingMove::Wander);
    }

    #[test]
    fn cam_pan_speed_parse_clamp_and_roundtrip() {
        let d = LocalSettings::default();
        assert_eq!(d.cam_pan_speed, DEFAULT_CAM_PAN_SPEED);
        // 超范围夹紧
        assert_eq!(parse("cam_pan_speed=9\n").cam_pan_speed, CAM_PAN_SPEED_MAX);
        assert_eq!(parse("cam_pan_speed=0.1\n").cam_pan_speed, CAM_PAN_SPEED_MIN);
        assert_eq!(parse("cam_pan_speed=2\n").cam_pan_speed, 2.0);
        // 非法/缺项 → 默认
        assert_eq!(parse("cam_pan_speed=abc\n").cam_pan_speed, DEFAULT_CAM_PAN_SPEED);
        assert_eq!(parse("master_volume=0.5\n").cam_pan_speed, DEFAULT_CAM_PAN_SPEED);
        // roundtrip
        let back = parse(&serialize(&parse("cam_pan_speed=1.75\n")));
        assert_eq!(back.cam_pan_speed, 1.75);
    }

    #[test]
    fn lang_defaults_to_auto_and_parses_codes() {
        assert_eq!(LocalSettings::default().lang, LangPref::Auto);
        assert_eq!(parse("lang=en\n").lang, LangPref::Fixed(crate::i18n::Lang::En));
        assert_eq!(parse("lang=zh\n").lang, LangPref::Fixed(crate::i18n::Lang::ZhHans));
        assert_eq!(parse("lang=auto\n").lang, LangPref::Auto);
        assert_eq!(parse("lang=bogus\n").lang, LangPref::Auto, "非法值应回退自动");
    }

    #[test]
    fn parse_clamps_and_ignores_junk() {
        let s = parse("# comment\nmaster_volume=2.0\nsfx_volume=-1\nmusic_volume=abc\nmuted=YES\njunk-line\nx=3\n");
        assert_eq!(s.master_volume, 1.0, "超范围应夹到 1.0");
        assert_eq!(s.sfx_volume, 0.0, "负数应夹到 0.0");
        assert_eq!(s.music_volume, 1.0, "非法值应保持默认");
        assert!(s.muted, "muted=YES 应为真");
    }

    #[test]
    fn effective_volume_respects_mute_and_master() {
        let mut s = LocalSettings {
            master_volume: 0.5,
            sfx_volume: 0.5,
            music_volume: 0.8,
            muted: false,
            ..Default::default()
        };
        assert!((s.effective_sfx() - 0.25).abs() < 1e-6);
        assert!((s.effective_music() - 0.4).abs() < 1e-6);
        s.toggle_mute();
        assert_eq!(s.effective_sfx(), 0.0);
        assert_eq!(s.effective_music(), 0.0);
        assert!(s.muted);
    }

    #[test]
    fn missing_file_loads_defaults() {
        let p = std::path::Path::new("definitely_missing_settings_xyz.txt");
        assert_eq!(load(p), LocalSettings::default());
    }
}
