# 阶段 2B：Host 身份与迁移授权修复

日期：2026-11-18。本轮只处理槽位冒用、Leave 身份冒用、Takeover 未授权这三类缺陷及其旁路；未修改协议格式、Steam SDK、Proxifier、图形 UI、游戏世界或 Steam 探针。

## 根因、范围和信任边界

| 缺陷 | 原生产入口 | 原因 | 修复 |
|---|---|---|---|
| 冒用玩家索引 | `HostLockstep::receive_inbox` 的 Input、RoomState、PlayerReady、PlayerCfg | `slot_of(index)` 只验证索引存在，随后直接覆盖对应槽位及端点，未绑定实际来源 | 四种消息在分派前统一调用 `authorize_index`；Steam 必须匹配可信会话登记的唯一 SteamID |
| 冒用 Leave 身份 | 同入口的 Leave；ReconnectReq、PauseReq 存在类似身份旁路 | 按包体 identity 查找其他槽位，或允许来源端点回退，导致发送者能退出/恢复/控制他人 | 共用 `sender_slot`；Steam 使用真实来源 ID，包体非零声明必须与来源一致；不得代理其他槽位 |
| 未授权 Takeover | 同入口的 Takeover | 只排除自己，任何其他来源都能设置 `superseded` | 默认无授权；必须匹配协调层预先授予的 successor，并通过载荷检查，才能一次性退位 |

可信信息及其实际调用链：

- 实际发送者：`net-steam/src/transport_steam.rs::recv_messages_into_queue` 使用 SDK 消息的 `identity_peer().steam_id()`，`Transport::recv_from` 返回 `Peer::Steam { id, conn: None }`。包内字段不能设置这个 ID。
- 初始槽位：`SteamSession::finalize_lobby` / `identities` 通过 SDK owner 和成员表创建 `LobbyPlayerTable`，由客户端创建 Host 时传给 `set_client_identities`。玩家表确定的是“谁占哪个槽位”，不是“谁可以当房主”。
- 房间内槽位变化：`client/src/main.rs::steam_refresh_roster` 从 SDK 成员表刷新身份映射。该刷新发生于房间流程；已开始的对局/迁移使用固定参与者和世界索引，不能用重新排序的大厅名单替换世界槽位。
- 迁移后的槽位：`client/src/steam.rs::steam_do_takeover` 按既有参与者列表构建 `other_indices`、`identities`、`peers`，交给 `HostLockstep::takeover`。新 Host 不要求自己必须占世界 index 0。
- 房主授权：`net-steam/src/session.rs::lobby_owner` 从 SDK 查询当前 owner；新增 `refresh_takeover_authority` 将它与 Host 已登记的参与者交叉检查，再调用 `set_takeover_authority`。单纯属于 Lobby 或玩家表不能授予接管权。
- 包体 `index`、`identity`、`participants`、`seq` 都是不可信请求或交接数据，不能自行产生身份/房主授权。

Steam Peer 的身份比较使用 SteamID，不使用可替换的连接 handle。未登记、零值或重复绑定的 SteamID 不能通过索引请求或重连自行占槽；必须先由可信会话层同步映射。Steam 不使用 UDP 的兼容回退。

## 实现与授权时序

### 玩家消息

`HostLockstep::authorize_index` 保护全部四种携带索引的请求。错误来源的包在修改就绪状态、配置、输入或端点前被拒绝，`poll`、`poll_cfg`、`drain_cfg` 都经过同一检查。

`sender_slot` 同时用于 Leave、ReconnectReq、PauseReq 和 ReqFrame，避免只封住 Input 却允许通过恢复、暂停或补帧控制路径绕过登记要求。Steam 的 identity=0 表示没有额外身份声明，仍只能定位实际发送者自己的槽位；不能作为代理权限。暂停发起者使用已登记身份。

`set_client_identities` 现在明确是完整表替换：尾部缺项及 0 清为未知。身份改变的槽位清理旧端点、待处理/held 输入、配置、就绪、build_done、掉线状态、空闲和重连冷却，并撤销先前 successor 授权。未变化的身份不清理状态，反复刷新不会丢配置。

合法 Steam 重连按真实 ID 找回当前槽位，更新端点，并保留原有快照、Resync、暂停应答和限速逻辑。重连声明不能改变身份表。

### Leave 与系统事件

- Client→Host 的 Leave 只允许实际发送者退出自己的槽位。Host 用 `mark_dropped` 执行，随后沿用在线名单广播。
- Host→Client 的 Leave 是“当前房主自己离开”。Client 除了检查当前 Host 来源，也检查非零包体身份等于实际 Host ID；不会把代理其他玩家的 Leave 当成房主退出。
- 其他玩家掉线/离开由 Participants 在线集表达；没有新增代理 Leave 网络权限。
- 本地可信的 `mark_dropped`、`broadcast_leave`、暂停仲裁等 API 保留。网络请求不因此获得本地系统权限。

### Takeover

新增公开上下文入口：`HostLockstep::set_takeover_authority(Option<Peer>)`，默认 None。旧公开方法签名保持不变。

`client/src/steam.rs::refresh_takeover_authority` 在学习期、对战期及房间 Host 接收前刷新上下文：

1. 读 SDK 当前 owner；未知/自己/不在已登记参与集时撤销授权。
2. 只有有效的其他 owner 被设为 successor。
3. 收到消息时再次匹配真实来源与 successor，并调用 `takeover_payload_valid`。
4. 第一次接受后标记 superseded，保留来源并消耗授权；重复或其他候选消息不能替换已接受来源，`try_emit` 不再产帧。

`takeover_payload_valid` 仅验证形状，不授予权限：拒绝 `u64::MAX` 序号、空名单、超过 256 人、零 ID、重复 ID，以及 Steam 来源不在声明名单中的包。较旧快照 seq 本来可能是合法恢复基线，不能简单要求新基线大于旧 Host 的 seq；旧 Host 也不会应用 Takeover 的 seq，只会退位。

ClientLockstep 仍只缓存 Takeover 提案及真实来源，不会据此改变 Host。协调层 `poll_steam_migration` 在阶段 B 每次生效前重新检查 SDK owner 是否仍等于选出者且在在线参与集中。owner 改变或未知时不接管、不接受旧目标的恢复交接，沿用既有有界迁移超时，不从消息重选房主。Takeover 兜底路径还调用载荷检查。

`Game::update` 仍是既有 Steam 回调泵入口，没有新增并发、重入或 SDK 回调调用。授权是本帧 SDK 最新可见状态的快照，不声称读取 owner 是一次同步后端共识操作。观察到 owner 变化后会撤销旧授权；两次 owner 连续变化的完整自动恢复能力尚未实机验证。

## 测试与兼容性

本轮开始先执行了 `cargo test -p net --offline audit_host_rejects -- --ignored`，三条均实际失败。修复后移除三条 `#[ignore]`，原输入与原断言未删除或弱化：

| 审计 | 修复前 | 修复后 |
|---|---|---|
| `audit_host_rejects_other_players_input_index` | FAIL | PASS，默认运行 |
| `audit_host_rejects_leave_for_another_identity` | FAIL | PASS，默认运行 |
| `audit_host_rejects_untrusted_takeover_proposal` | FAIL | PASS，默认运行 |

它们未反映在阶段二的 95 PASS / 0 FAIL 中，是因为标准 `cargo test` 不执行 ignored 测试。95 PASS 从来不代表这三条通过。本轮已将它们纳入同一标准 net 入口，不需要额外的过滤参数或 `--ignored` 才能防回归；其他仍 ignored 的独立审计不算通过。

新增 8 条 `auth_*` net 测试覆盖：

1. 全部索引包在三个 Host 接收入口中拒绝越权，合法自己消息仍通过。
2. 未登记 SteamID、重复 ID 表失败关闭。
3. 自己 Leave、冒用他人/房主、未知来源、合法房主离开及非法代理 Leave。
4. 伪造重连/暂停/恢复被拒，合法重连得到自己的快照索引；连接 handle 改变不改变 Steam 身份。
5. 原表刷新保留状态，槽位互换清旧状态，重连后绑定新槽位，尾部槽位移除和授权失效。
6. 已登记成员不能自行接管，合法授权接管、非法基线/名单、重复交接及候选替换。
7. successor 授权撤销/改变后拒绝迟到提案；允许经授权的旧快照基线，但不会修改旧 Host 的 seq。
8. 迁移后的非零 Host 世界索引，旧 Host 不得代替其他玩家发送输入/Leave/恢复/暂停/Takeover，但可以归队自己的原槽位。

另有 1 条客户端 `migration_authorization_requires_current_owner_not_merely_membership`，验证成员不等于 owner 授权、owner 变化撤销既有选举结果、未知和局外 owner 不生效。

合法正例夹具的必要调整：`net/src/lib.rs` 的模拟 Steam Host 原先没有会话登记，现在显式配置各真实测试 ID；原有授权成功的 Takeover 测试显式提供 successor；若干 UDP 用例补上此前省略的已知端点；暂停恢复正例改为声明自己的 ID；一个迁移 FakeTransport 修正实际来源与已登记 peer 不一致的问题。原三个安全审计未改输入或断言，原有正例断言均保留。

UDP 不提供 Steam 的认证能力。保留既有 LAN 的首次端点绑定兼容行为，已绑定端点不能被其他来源覆盖；Leave/恢复按该端点找回自己的槽位。有登记身份时仍检查声明；没有登记身份时不让包内身份指向其他槽位。这不是带凭据的跨端口重连协议：没有已绑定端点的新 UDP 地址不能仅凭声明随机 identity 接管已有玩家。本轮没有扩大为 LAN 身份认证重做。

## 最终实际验证结果

| 命令/测试组 | PASS | FAIL | ignored | 退出码 |
|---|---:|---:|---:|---:|
| `cargo test -p net --offline audit_host_rejects` | 3 | 0 | 0 | 0 |
| `cargo test -p net --offline` | 106 | 0 | 19 | 0 |
| Steam workspace：client | 146 | 0 | 4 | 0 |
| Steam workspace：game-core 单元测试 | 355 | 0 | 12 | 0 |
| Steam workspace：round_config_flow | 3 | 0 | 35 | 0 |
| Steam workspace：net | 106 | 0 | 19 | 0 |
| Steam workspace：net-steam | 13 | 0 | 1 | 0 |
| Steam workspace 合计 | 623 | 0 | 71 | 0 |

完整命令：

```powershell
cargo test -p net --offline audit_host_rejects
cargo test -p net --offline
cargo test --workspace --features client/steam --offline -- --quiet
cargo check --workspace --all-targets --features client/steam --offline
cargo check --workspace --all-targets --offline
git diff --check
```

两种 all-targets 构建检查均通过；原有 unused 等警告保留。原 19 条分派回归及阶段二转为默认的其他回归均保持通过，未发现默认启用用例回退。中间验证发现的身份夹具问题与 UDP 已绑定端点兼容问题已修复，不通过忽略用例或恢复 Steam 不安全回退来消除失败。

日志/退出状态和本轮独立差异位于 `target/host-auth-audit/`：

- `targets.log`、`net-final.log`、`workspace.log`
- `check-steam.log`、`check-default.log`、`exit-codes.json`
- `summary.json`：自动从实际测试摘要统计，附 Git commit、脏工作区状态和五份源码 SHA256。
- `stage2b.patch`：相对于本轮开始时已有脏文件的差异；`*.before.rs` 为对照副本，不是 Git 回退。

## 下一阶段条件

本轮离线验收满足：三个已知授权审计转为默认 PASS，合法身份/离开/接管/归队正例保持通过，统一接收分派未回退。可以进入既定的三机最小锁步输入帧测试。

本轮未启动真实 Steam 三机、未真实触发 SDK owner 转移，因此**合法迁移的在线可用性与 SDK owner 可见时序仍未验证**。下一阶段应先验证这份构建的正常三端输入/权威帧，再在独立授权验收中验证指定 owner 交接、旧 Host 归队、成员加入导致的槽位变化；不应把离线正例写成完整房主迁移已实测通过。

阶段二仍记录的无效 World 快照与基线原子提交、跨轮旧帧/配置等独立问题不属于本轮三个授权缺陷，原审计仍保留。本轮没有将它们隐含标记为解决，也没有进入完整游戏模拟。
