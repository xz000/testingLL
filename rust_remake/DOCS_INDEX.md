# 文档索引（DOCS_INDEX）

> 用途：本表给出**每份 `.md` 的角色与权威性**，避免新会话把**历史/过时**文档当真值。
> 当前复核入口是 **`CURRENT_AUDIT.md`**；`HANDOFF.md` 用于历史交接。098c 原版行为以 `098c/out/war3map.j` 为依据，当前游戏行为以 Rust 代码为依据；原版差异可以是有意设计。
>
> **2026-11-20 整理**：近期有证据的结论从[已校核文档](docs/reviewed/README.md)进入。根目录现存专题与计划保留原路径，较早的归档仍位于 **`archive/`**。
> 检索 098c 用 `tools/jass_find.py <regex>` 等（见 `tools/README.md` §7：`jass_find`/`jass_where`/`jass_func`/`dump_tooltips`）。

## A. 复核记录与既有台账

Steam v116 的学习、战斗、结算与恢复交界见 [对局阶段与计时复核](docs/reviewed/STEAM_MATCH_FLOW.md)（2026-12-12）。

这些文档是代码分析和历史结论，不替代代码。除明确注明本轮已核实的条目外，既有“已对齐”状态尚未重新审计；原版行为以原始 JASS 为依据，当前实现以 Rust 代码为依据。复核范围见 `CURRENT_AUDIT.md`。

| 文档 | 角色 |
|---|---|
| [已校核文档](docs/reviewed/README.md) | 近期已核结论及适用范围 |
| [CURRENT_AUDIT.md](CURRENT_AUDIT.md) | **当前审计台账**：证据规则、覆盖状态和待办 |
| [ARCHITECTURE_REVIEW.md](ARCHITECTURE_REVIEW.md) | **架构梳理（进行中）**：现状调用链、状态边界、问题归组及分步工作顺序 |
| [MOVEMENT_PHOENIX_AUDIT.md](MOVEMENT_PHOENIX_AUDIT.md) | **2026-11-10 复核**：原版移动、冰面与凤凰；公式输入差异和待验证项 |
| [PLAYER_COLLISION_AUDIT.md](PLAYER_COLLISION_AUDIT.md) | **2026-11-10 复核**：原版与 Rust 的玩家重叠、碰撞与测试缺口 |
| [NETWORK_DETERMINISM_AUDIT.md](NETWORK_DETERMINISM_AUDIT.md) | **2026-11-10 复核**：帧同步输入、确定性与网络测试基线 |
| [SKILL_ITEM_REVIEW.md](SKILL_ITEM_REVIEW.md) | **2026-11-10 复核**：回溯、疾风步与守护之盾的持续时间 |
| [STEAM_THREE_ACCOUNT_TESTS.md](STEAM_THREE_ACCOUNT_TESTS.md) | **2026-11-11 测试清单**：三账号准备、复现步骤与记录模板 |
| `tools/STEAM_LOCKSTEP_3A1.md` | **2026-11-18 真实 Steam 锁步实测**：600/3600 帧逐帧一致、API 调用链、构建/回收命令、验证边界 |
| [Steam 历史实验索引](docs/reviewed/STEAM_LOCKSTEP.md#历史实验索引) | 各轮构建、实测边界及后续复盘 |
| [统一消息分派](LOCKSTEP_RECEIVE_DISPATCH.md) · [Host 授权](HOST_AUTHORIZATION.md) | 阶段二及 2B 的实现依据和原始离线回归 |
| `SKILL_ALIGNMENT_LEDGER.md` | **主台账（活）**：逐技能 098c 事实表 + 状态列；§11 基准审计；§12/§13 A2 移动；**§14 JASS↔Rust 全量对齐矩阵**；§15 缺口/近似深挖；§16 F5/F6 规划；§17 血剑 & F 槽；**§18 技能描述审计**；**§19 弹体回调集复核**；**§20 S016A 弹跳弹深挖**；**§21 第二轮逐回调深挖+修复**；**§22 近似/遗留复核结论**；协议史 |
| `SKILL_CODE_AUDIT_098c.md` | **代码基准审计**：逐技能从 098c 代码抽 damage/duration/cooldown/range/speed + 生成标志，与 def 对照 |
| `JASS_FIELDS_098c.md` | 098c 两字母字段/回调语义（`Q/S`、`mI.lI`、`yO,oR`、`Jv`≠`Gv`、`kv` vs `Kv`、`jn`、`Hr`…）|
| `ITEM_AUDIT_098c.md` | 道具 24 格逐项（买/卖/效果）|
| `ECONOMY_RECHECK.md` | 经济奖励（起始金/每回合/计分）|
| `098C_DIFF.md` | **系统级** 098b↔098c 差异（张力/移动/物理/成长/计分/回血/岩浆），A1–A8 已结案 |

> 击退系数明细原在 `archive/KNOCKBACK_ALIGNMENT.md`，已并入台账 **§14.3/§14.5** 并归档。

## B. 在办的计划/设计档（非技能真值）

| 文档 | 角色 |
|---|---|
| `HOST_MIGRATION_LEARNING_PLAN.md` | **学习期房主退出/主机迁移**（M0–M5、S1–S6 已完成；§16 迁移抖振+换主机系统暂停；§17 F 系列；§17.8 报递延迟；§17.9 E1/E2；**§17.10 陈旧 owner 自接管残余风险（暂不修，含成因/证据/P7-lite 方案）**）|
| `ALIGNMENT_REAUDIT_2026-10.md` | **增量对齐审计（只读）**：**F1/F2/F8 已修复（协议 66/67）**；**F3 已核对 + F4 已清扫**（凤凰弹数值测试 + 过时 TODO 注释移除） |
| `ASPECT_RATIO_PLAN.md` | **宽高比 4:3–21:9 动态布局（方案 2）**：**Phase A/B 已实施（`c741c6e`/`2830498`）**；Phase C 比例预设可选 |
| `S012B_PHOENIX_REWRITE_PLAN.md` | **S012B 凤凰冲刺重写（已实施 `651b208`，协议 67）**：098c `WB/UB/PB/tB` 对照、输入边沿/状态机/结束速度 |
| `RECONNECT.md` | 掉线/重连机制设计 |
| [REJOIN_RECOVERY_PLAN.md](REJOIN_RECOVERY_PLAN.md) | **归队恢复入口专项（2026-12-11，规划）**：商店 `HostGather/HostVerify` 过渡窗口、待归队状态、恢复基线与分阶段测试；最后两个归队提交尚未合入 `master` |
| `STEAM_DEMO_PLAN.md` | Steam demo（AppID `1042120`）出包方案（已实现，待 4 项真机验证）|
| `PRESENTATION_PLAN.md` | 表现层（P1–P5 + 击杀信息流已完成；P6 观战未启动）|
| `TRAINING_PLAN.md` | 单机训练场分期（P0 ✅；**P1-lite ✅ 统计 HUD / F5 重置 / 岩浆·缩圈·障碍开关**；AI 反击远期）|
| `I18N.md` | 多语言（中文/English）|

## C. ⚠ 历史归档（`archive/`，**勿当真值**）

> 全部物理位于 **`archive/`** 子目录，顶部带历史横幅；保留作参考/追溯，**不是真值**。

| 文档 | 说明 |
|---|---|
| `archive/EXIT_MENU_RECONNECT_PLAN.md` | 联机 R 系列（Esc 退出菜单/重连/迁移/暂停；已完成；P7 残余见 `HOST_MIGRATION_LEARNING_PLAN.md` §17.10）|
| `archive/LEAVE_REJOIN_PLAN.md` | 主动离开 + 三因归队（L1–L5 已完成并真机验收）|
| `archive/REJOIN_DETECT_PLAN.md` | “连回上一局”检测（H1–H4 已完成并真机验收）|
| `archive/LEARNING_PHASE_NET_PLAN.md` | 学习期联机（E1–E3/E5 已完成并验收）|
| `archive/DISPLAY_CAMERA_PLAN.md` | 显示/相机设置（S1–S4 已完成；手感调整转入当前打磨计划）|
| `archive/SKILL_PER_LEVEL_AUDIT.md` | 逐档表**按 tooltip** 建立，已多处与 098c 代码不符 → 用 `SKILL_CODE_AUDIT_098c.md` |
| `archive/JASS_AUDIT_098c.md` | 早期逐技能事实汇编；数值/状态以台账+代码审计为准 |
| `archive/KNOCKBACK_ALIGNMENT.md` | 击退系数改动记录（已并入台账 §14）|
| `archive/SKILL_STATE_AUDIT.md` / `archive/MAGNITUDE_AUDIT.md` / `archive/P0_AUDIT_RECORD.md` / `archive/P0_RECHECK.md` | 早期技能/数值审计 |
| `archive/UI_AUDIT.md` / `archive/ROOM_UI_REVIEW.md` / `archive/SETTINGS_ALIGNMENT_AUDIT.md` / `archive/AOE_VISUAL_AUDIT.md` | UI / 设置 / AoE 视觉 审计（已完成）|
| `archive/UI_MASTER_PLAN.md` / `archive/LOBBY_UI_PLAN.md` / `archive/STEAM_UI_REDESIGN.md` / `archive/ROOM_SETTINGS_PLAN.md` | UI 计划（已完成 / 被取代）|
| `archive/KEYBINDS_PLAN.md` / `archive/ICON_PACK_PLAN.md` / `archive/AUDIO_PLAN.md` / `archive/AUDIO_SCRIPT.md` | 键位 / 图标 / 音频 计划（已实施；音频素材待替换）|
| `archive/STEAM_MULTIPLAYER_PLAN.md` | Steam 联机三阶段计划（已完成）|
| `archive/CODE_PHASE_RECORD.md` / `archive/FIX_ROADMAP.md` / `archive/GAMEPLAY_FIX_PLAN.md` | 早期代码阶段记录 |
| `archive/HANDOVER.md` | 更早的交接说明（被 `HANDOFF.md` 取代）|
| `archive/FRAME_SYNC_*.md` | 帧同步方案比较/设计（历史决策）|
| `archive/PORT_098B_DECISIONS.md` | **098b 时期**的移植决策（历史；勿按 098b 行事）|
| `archive/RISK_ANALYSIS.md` / `archive/WORKFLOW_NOTES.md` / `archive/DEAD_CODE_CLEANUP.md` | 早期流程/风险/清理 |

> 冲突时先检查对应代码和证据；`HANDOFF.md` 和旧台账不是独立的行为真值。
