# 已校核文档

本目录收录 Circle Brawl 近期有源码、离线反例或实机记录支撑的结论。每条结论只适用于文中注明的范围。原版玩法以 098c JASS 为参考，Rust 源码描述当前实现，玩法取舍另记。

| 文档 | 校核范围 |
| --- | --- |
| [弹体碰撞与连携](PROJECTILES.md) | 098c 脚本、Rust 正式技能路径及 60Hz 离线反例 |
| [移动、冰面、凤凰与角色碰撞](MOVEMENT.md) | 098c 分支、凤凰输入及当前 Rust 逐帧反例 |
| [对战流程与结算](MATCH_FLOW.md) | 默认 FFA 的现行回归及仍存在的共用逻辑风险 |
| [Steam 与锁步](STEAM_LOCKSTEP.md) | 三机分派、权威帧与补帧的历史实测证据及其范围 |
| [Steam 对局交接审查](STEAM_MATCH_FLOW.md) | 房间、购物、终帧、归队和换主，含 2026-12-12 离线对照与验证边界 |
| [Steam 对局阶段调整方案](STEAM_PHASE_PLAN.md) | 2026-12-17 v118 固定轮数与平局，含三机统一帧、跨期开战归队、连续交接和接任房主离厅回退实测 |
| [Steam v120 验收与发布核对](STEAM_V120_RC.md) | 并发与跨轮归队、暂停和新房、版本隔离、上传回执及 Steam 公开分支实查 |
| [Steam v119 验收与上传记录](STEAM_V119_RC.md) | 正式版与 Demo 的 BuildID、三机验证、版本隔离、手测范围和[公告正文](../STEAM_UPDATE_v119_zh-CN.bbcode.txt) |

较早完成的专题复核仍可从这里查阅：[移动、冰面与凤凰](../../MOVEMENT_PHOENIX_AUDIT.md) · [角色碰撞](../../PLAYER_COLLISION_AUDIT.md) · [技能和道具](../../SKILL_ITEM_REVIEW.md) · [网络与确定性](../../NETWORK_DETERMINISM_AUDIT.md)。

[当前审计台账](../../CURRENT_AUDIT.md)记录正在推进的待办和交接，[全量文档索引](../../DOCS_INDEX.md)负责找到原始分析、测试报告及历史归档。后续新增本目录条目时，写清复核日期、适用模式、证据链接和未验证项。引用历史实测时保留 run ID 或原报告链接。
