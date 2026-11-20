# Steam 阶段 3A-2：单帧遗漏与正式补帧实验

2026-11-18。本轮**未达到注入后完整 600 帧验收**。真实日志已证明 C 的 seq=200 经正式 ReqFrame 成功恢复，但该轮随后两名 Client 均停在 seq=218，并伴随 SSH 中断及后续 Steam 会话超时；不能将部分恢复写为整轮 PASS。

## 修改范围

- `net-steam/examples/steam_lockstep.rs`：新增 `DropOnce::intercept`。仅显式 `drop-c-200-once` 模式、仅 Host、仅目标 C、仅第一次正式 `Packet::Frame { seq:200 }` 调用返回模拟本地遗漏；B 的同帧和 C 的重发不拦截。此分支不调用 Steam SDK，不写 `net_tx` / `sdk_send` 成功事件，而写 `fault_drop`、`sdk_called:false` 及明确的模拟返回说明。返回 `Ok(len)` 只表示故障装饰器吃掉该次数据，绝不是 SDK 交付成功。
- 同一装饰器为真实委托的发送记录调用时间窗口、`sdk_direct` 和 `queued`。direct 由正式传输发送计数的增量判断；已审查 `SteamTransport::flush_pending` 不增加该 direct 计数。SDK 真正调用点只知道位于该窗口内，没有编造 SDK 内部时间戳。
- `tools/steam-phase1.ps1` / `steam-phase1-node.ps1`：传递显式 `-FaultMode`，记录到 manifest/config/start。缺省 `none`；不能对非锁步或不足 202 帧的运行启用本注入。
- `tools/steam-lockstep-report.py::analyze_repair`：在原完整逐帧检查之外，要求唯一正确目标的遗漏、更高帧先到、正式 ReqFrame、Host 收到请求后回发原内容、C 真正接收后应用、B 正常消费，以及请求/重发数量相符。分别保留协议与自动化 FAIL。
- `tools/test_steam_lockstep_report.py`：新增缺失注入、冒充 SDK 调用、缺失 Host 请求、错误缓存内容、没有未来帧、对照轮意外注入、重复请求时间窗口等检查。总计 22 条报告器测试通过；测试入口 3 条单测通过。

没有修改 `net/src/lockstep.rs`、SteamSession、SteamTransport、正式帧缓存/补发、可靠发送标志、Channel、AppID、SDK、Proxifier、World、迁移或重连。上述正式网络源码的本轮前后 SHA256 核对一致。

## 正式调用证据

Host 的 `try_emit` 继续正常生成、广播、缓存 200，只有到 C 的第一条装饰器出口被吃掉。`net/src/lockstep.rs` 的 `Packet::ReqFrame` 分派臂先执行 `sender_slot` 来源校验，再从 `frame_buf` 查找并通过同一 Transport 发回对应帧；本轮未另写补帧函数。C 的请求来自正式 `ClientLockstep::try_advance` / `request_frame`，消费来自正式 `step_frame`。客户端没有用 seed 构造缺失帧。

## 四次实际运行，全部保留

均使用同一 EXE SHA256 `06E0753A8576DD519C40366BE2C02489CD23CDC1745A8C31AD48372565EBAF4C`、同一 DLL SHA256 `EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`、AppID 908660、150 秒全局上限及原 35 秒停滞阈值。没有增加隐式重试、跳帧或延长阈值。后两次是明示的新 run_id 独立运行，不替换之前失败样本。

| run_id | 模式 | A/B/C 实际帧数 | 整体/锁步/自动化 | 事实 |
|---|---|---|---|---|
| `lockstep-20261118T095114-8dbce987` | 对照 none | 600 / 600 / 600 | PASS / PASS / PASS | 0–599 一致，每帧一次，无补帧请求 |
| `lockstep-20261118T095323-97d761de` | drop-c-200-once | 0 / 0 / 0 | FAIL / FAIL / FAIL | SSH B 在入房控制阶段超时；未触发注入 |
| `lockstep-20261118T095755-cfa6dfc1` | drop-c-200-once | 600 / 218 / 218 | FAIL / FAIL / FAIL | 注入一次、200 恢复成功；随后 B/C 缺少 218–599，SSH/SCP 同期中断 |
| `lockstep-20261118T111740-7ad5c14d` | drop-c-200-once | 0 / 0 / 0 | FAIL / FAIL / FAIL | 全部 frame_stall seq=0；未触发注入；B/C 有到 A 的 MiscTimeout |

原始目录：`target/steam-lockstep-3a2/<run_id>/`。每轮三端 `A/B/C/events.jsonl`、`console.log`、`stderr.log`、`exit.txt`、`result.json`、`artifacts.json` 均已最终回收。manifest/config 保留 AppID、SteamID、角色、构建指纹和模式。600/218/218 轮曾缺日志的原报告保存在 `report.before-recovery.json`；显式 SSH/SCP 恢复记录为 `recovery.json`，恢复后的 `report.json` 仍为 FAIL。原 `controller.json` 的 SSH/SCP 失败原因未删除，即使恢复成功也不把原自动化轮次改为通过。

各轮 `executed-sources/` 和 `executed-source-sha256.json` 保存与 manifest 一致的测试及正式网络关键源码。完整汇总为 `target/steam-lockstep-3a2/summary.json`。本轮修改相对于开始时源码的补丁为 `validation/stage3a2.patch`，不是将此前整个脏工作区差异混作本轮改动。

## seq=200 的真实补帧时间线

以下来自 `095755-cfa6dfc1`，每一行时间是**该节点进程内 mono_us**。不同进程起点不同，不得拿 A/B/C 数字直接相减计算网络延迟；跨端仅通过 Peer、seq、内容哈希和因果链关联。

| 节点 | mono_us | 事件 |
|---|---:|---|
| A | 13,329,104 | Frame(200) 正常委托发送给 B，sdk_direct=true，queued=false |
| A | 13,329,511 | 对 C 唯一一次本地 fault_drop；sdk_called=false |
| A | 13,362,029 | 生产接收入口收到真实 C SteamID 的 ReqFrame(200) |
| A | 13,362,243 | 生产 Host 从缓存回发 Frame(200) 给 C，sdk_direct=true，queued=false |
| B | 15,534,382 | 正式 Client 接口应用 Frame(200)，一次 |
| C | 13,470,206 | 先收到 Frame(201)，暴露缺口 |
| C | 13,470,590 | 正式 Client 发出 ReqFrame(200)，sdk_direct=true，queued=false |
| C | 13,482,261 | 从真实 Host 接收补回的 Frame(200) |
| C | 13,482,586 | 正式 Client 按序应用 Frame(200)，一次；随后继续消费已缓存帧 |

原始内容哈希 `404172c3f08cc6ea` 在 Host 的原始帧、遗漏记录、B 的帧、缓存回复和 C 的实际应用帧一致；原完整逐帧字节核查也保持通过于三端共有的 0–217。各节点另有便于查阅的 `repair-timeline.jsonl`（199–202 的原事件子集），完整原 JSONL 不被该子集替换。

- ReqFrame(200) 发送 **1 次**，Host 接收 **1 次**，Host 补发 **1 次**，C 接收 **1 次**，C 应用 **1 次**。
- C：未来帧到应用恢复 **12.380ms**；请求记录到补帧收到 **11.671ms**；请求记录到应用 **11.996ms**。
- Host：收到请求到回发记录 **0.214ms**；本地丢弃到回发记录 **32.732ms**。
- C 的直接 SDK 委托调用位于本机 `[13,470,573, 13,470,586]us` 窗口；这不是 SDK 内部精确执行点，也不是跨机单向延迟。

## 15 次调用节流：本轮能与不能证明的事

两轮真正运行到 200 的测试总计只有上述 1 次 ReqFrame；本次 C 的重复请求数为 0，**相邻发送间隔不适用**。未观察到过量请求，但不能因此确认长 RTT/持续缺帧下的节流安全。

`REQ_FRAME_EVERY=15` 仍是调用次数，不是 250ms 墙钟计时。无图形入口约毫秒级轮询，因此源码中“约 0.25 秒”的说明不能直接用于此入口。若需多次请求，报告器会给出实际单机记录间隔及两个 SDK 调用窗口间的上下界；对应离线双请求回归已通过。本轮未为制造重复请求而额外延迟回复、改超时、改 SDK 或修改正式节流。**持续缺口下是否过量请求仍未实测**，需要后续另获授权的回复延迟/持续遗漏实验。

## 后续停滞和剩余不确定性

600/218/218 轮中，两名 Client 都实际消费到 217，之后未再收到可揭露 218 缺口的未来帧，因此没有 ReqFrame(218)。它与已经成功补回的 200 是不同事件。最大回调间隔 A/B/C 为 269.935 / 275.082 / 201.389ms，不能解释为某节点停回调 35 秒。B/C 后续各记录两次到 A 的 `ProblemDetectedLocally/MiscTimeout`；A 在控制器发现 SSH 失败后的诊断收尾退出，故后期会话失败可能受到退出影响，不能倒置为最初停滞的已确认根因。

最后一轮最大回调间隔仅 A/B/C 101.820 / 82.207 / 76.602ms，仍未收到足以开始产帧的输入，B/C 各出现三次到 A 的 MiscTimeout。三端身份、Lobby 及 GO 已记录，但没有首帧；这一轮根本没有执行到注入分支，不能当成故障注入本身导致断连的证据。

本阶段未改 Proxifier，也没有代理开关对照；不能认定代理、账号、机器或 SDK 是根因。没有为了得到 PASS 而无限增加轮次。当前交付为：**补帧链真实证据已取得，完整 600 帧注入验收未满足**。下一步应先恢复 A↔B/C 的稳定通信，再用完全相同命令补做一轮，不需要先修改正式 ReqFrame 协议。

## 命令与离线验证

在 `rust_remake`：

```powershell
cargo build --offline -p net-steam --features steam --example steam_lockstep
cargo test --offline -p net-steam --features steam --example steam_lockstep
python -m unittest discover -s tools -p test_steam_lockstep_report.py

powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode drop-c-200-once -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2
```

测试入口 3 PASS；逐帧/恢复报告器 22 PASS；原阶段一报告器 7 PASS。正式 net 在受限网络沙箱中 104 PASS / 2 FAIL / 19 ignored（两项 UDP 回环收不到包），沙箱外实际重跑为 **106 PASS / 0 FAIL / 19 ignored**；两次结果分别保留，不把受限执行失败静默删掉。没有重跑无关 workspace 全量测试，也没有新增生产接口或跳过断言。
