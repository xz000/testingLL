# 阶段二：Lockstep 统一接收分派审计与离线验证

后续状态：本文件保留阶段二的历史结果。下文列出的三条 Host 授权失败已在阶段 2B 修复并转为默认回归，见 [Host 授权修复记录](HOST_AUTHORIZATION.md)；不再作为当前未修复项。

日期：2026-11-18。范围：正式 `net` 接收路径、必要的一处 Steam 客户端调用适配、离线回归。
不包含新的 Steam 探针、真实三机运行、游戏世界开发、SDK 或系统配置修改。

## 本轮结论

两条目标审计测试已先复现失败，再通过正式代码的统一分派修复；测试中的发包顺序和断言未改变，也没有额外补发测试消息来消除症状。

`HostLockstep` 与 `ClientLockstep` 分别只有一个生产代码中的 `transport.recv_from()` 调用点。每个实例独占 Transport；各阶段共享解码和分派，等待特定消息时保留其他运行期消息。

所有原先默认启用的测试在允许本地网络的环境中通过；这不是全部历史审计问题已经修复的声明。`net` 仍有 22 条明确标记的 ignored 审计测试，包含本轮新增的一条独立 Host 授权缺陷探针。

## 修改文件与接口

| 文件 | 本轮变更 |
|---|---|
| `net/src/lockstep.rs` | Host 共用 `receive_inbox`；Client 共用 `receive_one` → `dispatch_packet` / `pump_inbox`；有界类型化缓存、统一当前 Host 来源校验、恢复基线与缓存失效；将 9 条已修复审计用例转为默认回归 |
| `net/src/lockstep/dispatch_tests.rs` | 新增 19 条默认启用的分派回归，以及 1 条 ignored 的独立 Host Takeover 授权缺陷探针 |
| `client/src/steam.rs::finish_migration_with_snapshot` | 使用类型化 `recv_snapshot`，保留现有目标 Host、定向 index 和阶段检查，删除会丢弃其他消息的原始 Packet 扫描 |
| 本文件 | 接收路径清单、缓存规则、测试结果与限制 |

公开方法的参数和返回类型保持不变。行为有意强化：来源不合法的运行期权威消息被拒绝；`recv_packet` 是“已分派消息的观察入口”，不能把返回值再作为第二条消息应用。正式客户端已不依赖这个原始扫描入口。

`recv_snapshot` 交付快照后，`step_frame` 在匹配的 `apply_resync` 前不推进；调用者也可在已确认自己的世界基线后显式调用 `set_start_seq`。本轮没有把网络层变成 World 校验或 World 提交层。

## 全部接收入口清单

| 原入口 | 原行为及误吞风险 | 当前路径 |
|---|---|---|
| Host `poll` | 处理输入、RoomState、配置、补帧、Leave、ReconnectReq、Takeover、PauseReq | `receive_inbox(rcv, false)`；原 tick/冷却/旧 Host 通知重发仍只由 `poll` 驱动 |
| Host `poll_cfg` | 只接 PlayerCfg，其他消息被丢弃 | 同一个 `receive_inbox(rcv, false)`，不额外驱动 tick |
| Host `drain_cfg` | 排空所有在途数据，可能吞 Leave/Takeover | `receive_inbox(..., true)`，仅显式过滤 PlayerCfg，其余按正常 Host 分派 |
| Client `recv_packet` | 返回原始解码包，由上层扫描后丢弃非目标消息 | `receive_one` 先校验和分派，再返回观察结果 |
| Client `recv_takeover` | 扫描仅返回 Takeover，吞快照等其他包 | `pump_inbox`，取交接提案缓存 |
| Client `recv_participants` | 扫描仅返回名单，缺少一致的来源校验 | `pump_inbox`，取 Host 在线名单 |
| Client `recv_start_config` / `recv_roster_ready` | 两种扫描会互吞，以及丢其他控制消息 | 共用 inbox，分别取对应状态 |
| Client `recv_room_inbox` | 仅保存 StartConfig/RosterReady，丢其他运行期消息 | 共用 inbox，取两个房间状态 |
| Client `recv_cfg_all` | 扫配置时吞 Leave 等包 | 共用 inbox，取配置最新值 |
| Client `recv_snapshot` | 扫快照时吞配置、Takeover、Resync、帧等包 | 共用 inbox，优先取未消费的定向快照，再取广播快照 |
| Client `rejoin_step` | 节流 ReconnectReq，调用原扫描快照入口 | 公开调用方式不变，间接使用新 inbox |
| Client `pump_frames` / `step_frame` | 各自读 Transport，保留消息集合不一致，帧重复可挤占容量 | 共用 inbox；前者不推进，后者每次严格推进一帧 |
| Client `pump_learning` | 丢帧/配置；非 Host 快照和哈希可进入缓存 | 共用 inbox；合法 Host 包用于存活判定，其他阶段的数据保留 |
| Client `apply_resync` | 扫描时吞其他包，未校验来源，未绑定已交付的快照 | 共用 inbox；只有当前 Host 且序号匹配已交付快照时应用恢复基线 |
| Steam 客户端 `finish_migration_with_snapshot` | `recv_packet` 循环只选快照，手工回投 Takeover，丢配置/Resync 等 | 类型化快照读取；其他消息始终由 net 缓存 |

生产代码仍直接调用底层接收的函数只有：

- `HostLockstep::receive_inbox`：该角色的唯一解码与处理循环。
- `ClientLockstep::receive_one`：该角色的唯一解码、来源校验和分派入口。

测试用 Transport 的 `recv_from` 实现及测试直接检查 Transport 的调用不属于独立的生产消费者。`handshake.rs` 是握手角色持有 Transport 时的入口，本轮没有修改它；它不与 Lockstep 实例共享所有权。

## 消息缓存、顺序与来源

| 消息 | 保存和消费策略 | 身份与失效 |
|---|---|---|
| Frame | 最多 512 条，按 seq 排序，同一 seq 去重；同一链上内容冲突或容量超限返回 `InvalidData`，不跳帧；记录本地入站次序用于恢复屏障 | 仅当前 Host；Host 切换或显式设新起点清空；恢复仅保留 Resync 屏障之后且 seq 达到基线的帧 |
| Snapshot | 广播与定向分别单槽，记录来源/seq/index；每槽保留较新 seq，同 seq 以最近到达为准（学习状态可同 seq 更新）；定向回复优先，不被广播覆盖 | 仅当前 Host；交付时记录恢复所用 seq；迁移媒体缓存另保留最新 `(bytes, seq)`，其来源由所属 Host 确定；retarget 时一起清空 |
| PlayerCfgAll | 单槽最新值，等待快照/房间/学习/收帧不会消费它 | 仅当前 Host；retarget 清空；协议没有 round 字段，不能识别同 Host 发来的跨轮迟到配置 |
| StartConfig / RosterReady | 分别为一个待消费标志和单槽最新房间状态 | 仅当前 Host；retarget 清空 |
| Leave | 一条待消费的房主离开事件，重复通知合并 | 必须来自当前 Host；retarget 清空，防止旧 Host 离开通知影响新 Host |
| Takeover | 延续既有“最新一条提案”缓存，保留真实来源、基线 seq、参与者；它不是已授权的换主机事件，不自动改 Host/expect_seq | 允许非当前 Host 的候选提案；真正授权仍由 `client/src/steam.rs::poll_steam_migration` 的选举与来源过滤完成；retarget 清空旧提案 |
| Resync | 最多 16 个不同基线的控制记录，保留入站屏障；同基线重复合并，不移动第一次屏障；等待一个基线不吞掉另一个尚未消费的后续基线；超限报错 | 仅当前 Host；应用时必须匹配已交付快照 seq，缺少快照时不推进，不匹配时报错；retarget/显式 set_start_seq 清空 |
| StateHash | 沿用 32 条有序上限，同 seq 合并；按 seq 取走用于比对 | 仅当前 Host，包含学习期；retarget/新起点/恢复时清理旧链哈希 |
| Participants / ParticipantsAll / PauseState | 分别保留最新状态；PauseView 非消费式读取 | 仅当前 Host；retarget 清空 |
| 未知 tag / 格式错误 / 错误方向 | 不进入运行期缓存，不阻止后续合法消息分派 | 不是合法消息误吞；握手包不在 Lockstep 阶段重放 |

Client 每次 pump 至多读取 1024 个原始消息（包括拒绝和格式错误的包）；预算耗尽后剩余数据仍在 Transport 中，下一次 pump 继续。不使用无界的全 Packet 历史队列。

Host 保持原有运行期消息仲裁逻辑，统一入口并不代表已修好 Host 的全部身份绑定问题，见下文独立缺陷。

### 恢复与角色切换

1. 收取快照只交付字节，不在 net 层反序列化或应用 World。
2. `apply_resync` 必须匹配此次交付的快照 seq；广播 Resync 不能在未交付快照时单独移动本端世界基线。
3. 恢复时屏障之前的帧即使 seq 相同也不得沿用。若起始帧在清理后缺失，立即 `ReqFrame(seq)`；没有后继帧也能主动补齐。请求或回复丢失时沿用 `REQ_FRAME_EVERY` 节流，不要求后继帧出现。
4. 屏障之后的同序号帧可以替换旧链缓存，并且只应用一次；重复 Resync 不会清掉已收的新链帧。
5. `retarget_host` 在 Host 真正变化时清空全部 Host 所属缓存、pending 和补帧节流。同一 Host 的幂等 retarget 不丢已有结果。切换后旧 Host 的迟到权威包被来源校验拒绝。
6. `into_transport(self)` 消耗旧角色实例，未读消息仍保留在 Transport 中；不把已经解码的旧角色权威帧重放给新角色。`HostLockstep::takeover` 在移交前显式选择缓存/本机快照基线。离线测试验证了未读新角色配置仍可由接管后的 Host 接收。

Transport 当前没有权威 epoch / round 标记。这里的 Resync 屏障是本机实际接收顺序，不是对不可见发送历史的推测；无法辨认同 Host、同 seq、屏障后才到达的旧世界数据。Steam 的有序可靠传输与 UDP 乱序的能力不同，本轮没有改变协议来消除这种先天歧义，也没有声称完成全部迁移安全验证。

## 实际验证

修改前分别运行两个目标 `--ignored` 用例，得到 `AUDIT_CFG_LEAVE_LOST` 与 `AUDIT_REJOIN_CFG_LOST`，均失败。修改后取消它们的 ignore，两个原断言均通过，完整 net 测试中继续默认执行。

同时转为默认回归的另外 7 条已有测试：

- `audit_host_gather_preserves_leave_at_learning_boundary`
- `audit_client_ignores_resync_from_non_host`
- `audit_learning_ignores_non_host_snapshot`
- `audit_learning_ignores_non_host_state_hash`
- `audit_learning_non_host_snapshot_not_used_for_takeover`
- `audit_rejoin_rejects_resync_for_different_snapshot`
- `audit_rejoin_mismatched_baseline_diverges_with_real_world`

新增 19 条通过的分派测试覆盖：所有 12 个 Client 接收入口保留其他阶段数据；Leave/配置的两种顺序；已选出 Host 的 Snapshot/Takeover 两种顺序；任意提案不自动授权；帧/哈希乱序及重复；恢复前后同序号不同帧；无后继帧的主动补帧及请求节流；延迟/重复/提前到达的 Resync；多基线及不匹配处理；定向快照不被广播覆盖；跨阶段来源伪造；retarget 的缓存及在途旧 Host 数据；容量超限显式报错；Host 配置入口保留控制消息且不额外驱动 tick；Transport 唯一所有权转移；非法与错误方向包不会阻挡后续合法包。

最终实际运行：

```powershell
cargo test -p net --offline
cargo test --workspace --features client/steam --offline -- --quiet
cargo check --workspace --all-targets --features client/steam --offline
git diff --check
```

| 检查 | 结果 |
|---|---|
| net 全包单测 | 95 PASS，0 FAIL，22 ignored；doc-tests 通过 |
| 新增分派用例 | 19 PASS；另 1 条独立安全审计默认 ignored |
| workspace client（含 Steam 功能） | 145 PASS，0 FAIL，4 ignored |
| workspace game-core 单元测试 | 355 PASS，0 FAIL，12 ignored |
| workspace round_config_flow 集成测试 | 3 PASS，0 FAIL，35 ignored |
| workspace net-steam | 13 PASS，0 FAIL，1 ignored（需要真实 Steam 的初始化用例） |
| workspace 总计 | 611 PASS，0 FAIL，74 ignored |
| 全 workspace / all-targets / Steam 功能 check | 通过；保留既有 unused 等警告 |
| diff 空白检查 | 通过 |
| 本轮真实 Steam 三机 / GUI 交互 / 完整迁移 | **未执行、未验证** |

普通沙箱内最初两条 UDP 握手测试失败；相同代码在沙箱外两条均通过，最终 net/workspace 成功结果来自允许本地网络的执行环境。没有为测试放宽断言或修改握手实现。

日志和本轮独立源码差异（相对于本轮开始时的脏工作区，而非相对于 HEAD）：

- `target/lockstep-dispatch-audit/net-final.log`
- `target/lockstep-dispatch-audit/workspace-final.log`
- `target/lockstep-dispatch-audit/check.log`
- `target/lockstep-dispatch-audit/dispatch.log`
- `target/lockstep-dispatch-audit/independent-security.log`
- `target/lockstep-dispatch-audit/stage2.patch`（两份已存在源码本轮增量；新测试见独立文件）
- `target/lockstep-dispatch-audit/lockstep.before.rs`、`steam.before.rs`（只读比对用副本）

## 独立缺陷与未验证范围

以下命令是刻意运行尚未修复的安全审计，结果 **0 PASS / 3 FAIL**，不是默认测试回退：

```powershell
cargo test -p net --offline audit_host_rejects -- --ignored
```

- 既有 `audit_host_rejects_other_players_input_index`：Host 的 Input/RoomState/配置索引没有完整绑定真实来源。
- 既有 `audit_host_rejects_leave_for_another_identity`：Host 的 Leave 身份查找可以使用包体中他人的身份。
- 新增 `audit_host_rejects_untrusted_takeover_proposal`：Host 的 Takeover 分支仅排除自己，其他来源仍可令其 superseded；这在抽取统一入口前的代码中已存在。Client 侧选举过滤不等于 Host 侧已得到授权。

它们本轮只记录与复现，未扩大为 Host 权限/选举协议重做。后续应独立修复，并重新运行当前统一分派测试。

其他明确限制：

- 调用者必须先确认快照能正确恢复世界，再提交对应网络基线；目前部分客户端调用点仍在验证 World 前 `apply_resync`，也有 `.ok()` 忽略网络错误的路径。已有无效快照、延迟 Resync、广播快照归队等 ignored 审计不能当作通过，本轮未重做 World/基线原子提交 API。
- `drain_cfg` 仍按现有回合边界契约显式过滤在途 PlayerCfg。该协议没有轮次，无法证明每个被过滤的配置一定属于旧轮；本轮修好的是同时误吞 Leave/Takeover 等消息，未重做配置的 round 标记。
- 学习期现在保留帧，跨轮如何判定旧帧仍依赖上层世界/回合边界；已有相关 ignored 审计仍保留。本轮的 seq/恢复屏障测试不能代替完整回合一致性验收。
- Takeover 仍采用既有单条“最新提案”语义，非交接事件历史队列；不会自动信任候选者，但多候选互相覆盖的可用性问题未在本轮扩展为选举重构。
- 协议没有 World 生效确认、epoch 或可验证的发送历史，来源校验与接收顺序屏障不能提供它们。

可以在这次离线验收基础上安排下一阶段最小 HostLockstep/ClientLockstep 三机帧序与输入一致性测试；不能据此声明完整游戏、断线恢复或房主迁移已通过。无需改动本轮已经稳定的 Steam 通信探针来完成上述离线修复。
