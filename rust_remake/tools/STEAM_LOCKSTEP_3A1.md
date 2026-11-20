# Steam 阶段 3A-1：最小真实锁步测试

## 边界与正式 API

入口：`net-steam/examples/steam_lockstep.rs`。不创建 World、不启动窗口，不实现第二套线协议，也不经过图形客户端。AppID 固定 908660，与阶段一一致。

调用链：

1. `SteamSession::init` → `start_host_create` / `start_join_by_id` → `run_callbacks` / `tick_lobby`。三个真实 SteamID、AppID、Lobby owner 和完整成员集合均须通过校验。
2. 成员确认后 `prepare_transport`（现为无操作）→ `into_transport`，Transport 的所有权一次性交给正式 Lockstep。没有两个接收消费者，也不在转移前扫描 Steam 消息队列。
3. A：`HostLockstep::new(transport, 3, true)`、`set_local_identity`、`set_client_identities`。B/C：`ClientLockstep::new(transport, slot, host_peer)`。本夹具明确指定 A=0、B=1、C=2，全部节点验证同一映射；不测试 GUI 使用 `LobbyPlayerTable` 按 SteamID 排序分配槽位的流程。
4. 每个节点先持续驱动 Steam 回调及正式 `poll` / `pump_frames`，然后写 READY。控制端见全部 READY 后分别发送 GO。GO 到达时间允许不同；本节点 GO 前不发送测试包。
5. Client 调用正式 `send_input`。Host 调用正式 `set_local_input`、`poll`、`try_emit`。首帧前额外等待 `saw_all_clients`，确保两个认证客户端输入均到达，之后按约 60Hz 目标节奏采样最新输入产帧。
6. Client 仅通过正式 `step_frame` 返回值应用帧，并核对 `expect_seq` 恰好增加一。Host 仅记录 `try_emit` 实际返回的帧。初始 seq=0，不调用 `set_start_seq` 跳帧，不生成本地替代帧。

这是正式锁步的星形拓扑：B/C 上行到 A，A 向 B/C 广播；本轮不要求 B↔C 直接建立锁步通道。六方向的直接 P2P 能力属于已完成的阶段一。

`HostLockstep::try_emit` 的实际行为是采样最新输入，未有新输入时使用 held-continuous，未曾收到输入时可使用默认占位；**不是每一帧必须收齐新输入才推进**。若多个输入在一拍前到达，旧样本可被新样本覆盖。报告要求每帧有三个槽位、所有有效载荷来自相应节点的真实提交、样本不倒退；不错误要求 input sample 等于 authoritative seq，也不要求每个提交样本都被采样。

Host 正式缓存默认最近 60 帧，Client 正式入口按 seq 缓存、去重和顺序消费，并由其 `ReqFrame` 路径请求补帧。测试没有扩大这些缓冲或改写恢复逻辑。

图形客户端仍负责的内容包括：`client/src/main.rs` 的应用状态切换、配置/构建阶段、accumulator、输入采集、World 建立及实际 step；`client/src/netlink.rs::step_frame` 对 World 的应用。此次无需提取它们，不验证这些上层逻辑。测试循环持续处理网络，客户端可批量追上已有权威帧；60Hz 是 Host 目标产帧频率，不是三机对齐的墙上时钟。正式补帧节流含调用次数语义，本例的快速轮询不能视作游戏调度器的性能验收。

## 输入与日志

使用正式 `game_core::netcode::encode_player_input`，仅编码非零、持续变化的固定点移动目标。目标位模式包含 run_id 派生 seed、槽位、单调 sample，避免旧轮输入意外通过校验；没有创建物理世界，也不代表真实地图内的合法移动范围。连续量被 held 时编码保持一致。本轮不验证离散施法/队列动作是否全部执行。

`Observed` 只装饰正式 SteamTransport 的 send/recv 并写诊断；不更改包、不筛选、不重排、不自行补发。底层接收仍由正式 Host/Client 的统一分派入口触发；来源授权没有绕过。`net_rx` 保存真实 Peer 与正式 Packet 解码摘要，报告据此核查客户端帧来自当前 Host、Host 输入来自对应槽位 SteamID。

每节点 JSONL 含 UTC Unix ms、本进程 monotonic us、run_id、commit、AppID、节点，以及 identity/roster/ARM/GO、input_submitted、net_tx/net_rx、frame_applied、waiting_frame、frame_progress_resumed、repair_requests、lockstep_complete、callback_stats、p2p_callback/p2p_state、result。完整 stdout/stderr 独立保存，SDK 发送/接受/会话失败沿用现有传输层诊断。SDK 警告不抑制。

每个 `frame_applied` 保存实际 entries 的完整 hex 字节、seq、应用次数 1、角色及 FNV1a64 内容哈希。规范化编码：

```text
ASCII LLF1
seq: u64 little endian
entry count: u32 little endian
按槽位升序的 entries:
  slot: u8
  payload length: u32 little endian
  payload: 正式 PlayerInput 字节
```

Python 报告器独立重算输入生成值及每帧哈希，逐 seq 比较完整规范化字节，检查应用顺序、恰好一次、缺失/越界、身份/成员和输入来源。不能仅凭最终 seq 或远端哈希声明通过。FNV 只是可读内容摘要，三端一致性判断同时比较完整字节，不以其抗碰撞性作为授权机制。

本进程 35 秒无进展判为 FAIL，另有全局进程时间上限；失败后最多 2 秒继续诊断，不重新开始一轮、不跳帧。完成节点在控制端 RELEASE 前仍驱动网络，Host 可继续回答正式 ReqFrame。修复请求、收到 Frame 和继续应用的事件可按 seq 在同一进程日志关联；无请求时不能宣称已验证补帧恢复。

## 构建、执行、回收

本轮文件改动（既有未提交工作区全部保留，未提交/推送）：

| 文件 | 作用 |
|---|---|
| `net-steam/examples/steam_lockstep.rs` | 独立无图形入口、生产 Lockstep 调用、输入生成、只观察的 Transport 装饰器、逐帧记录、2 项单测 |
| `net-steam/Cargo.toml`、`Cargo.lock` | 注册 steam feature 门控的 example；仅为 examples/tests 增加 serde_json 开发依赖及其锁定依赖 |
| `tools/steam-phase1.ps1` | 可选 LockstepFrames 模式、选择 EXE/报告器、运行/源码指纹、复用原 SSH/SCP 流程；增加传输压缩 |
| `tools/steam-phase1-node.ps1` | 选择测试入口、传递帧数、部署哈希与残留进程检查、保留原计划任务生命周期 |
| `tools/steam-lockstep-report.py` | 独立内容重算、逐帧/来源/顺序核查、协议与自动化分开判定 |
| `tools/test_steam_lockstep_report.py` | 14 项正反例和收尾失败回归 |
| `tools/STEAM_LOCKSTEP_3A1.md`、`tools/README.md`、`DOCS_INDEX.md` | API 审计、操作步骤、真实结果和文档入口 |

正式 `net/src/lockstep.rs`、游戏模拟、迁移代码、Steam SDK、Proxifier 均未因本阶段修改。测试 Transport 装饰器不增加新的接收消费者或传输协议。

在 `rust_remake` 下：

```powershell
cargo build --offline -p net-steam --features steam --example steam_lockstep
cargo test --offline -p net-steam --features steam --example steam_lockstep
python -m unittest discover -s tools -p test_steam_lockstep_report.py

$steamIds = @((Read-Host 'PC-A SteamID'), (Read-Host 'PC-B SteamID'), (Read-Host 'PC-C SteamID'))
.\tools\steam-phase1.ps1 -SteamIds $steamIds -Rounds 1 -LockstepFrames 600 -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a1
# 仅在 600 帧逐帧报告通过后运行：
.\tools\steam-phase1.ps1 -SteamIds $steamIds -Rounds 1 -LockstepFrames 3600 -TimeoutSeconds 180 -OutputRoot target/steam-lockstep-3a1

python tools/steam-lockstep-report.py target/steam-lockstep-3a1/<run_id>
```

控制器复用既有 SSH/SCP、远端交互用户计划任务及本机 Worker。不需要 PC-A SSH 别名；B/C 使用 PC-B、PC-C。无 `-LockstepFrames` 时仍运行原阶段一程序/报告器。 控制脚本用于大厅、连通性及输入帧测试。控制器失败后的收尾可能在发出停止信号后强制结束测试进程，因此不能据此诊断 SDK 原生退出。

控制器自动回收每台 events.jsonl、result.json、exit.txt、stderr.log、console.log、artifacts.json。每轮目录另含 manifest.json（目标帧数、Git commit/dirty、EXE/DLL SHA256、关键源码 SHA256、超时）、git-status.txt、controller.json、report.json。远端原始目录仍保留在 SSH 默认工作目录下 `<run_id>`。

如需要单独查询、停止和重新取日志（替换 RUN）：

```powershell
ssh PC-B powershell -NoProfile -ExecutionPolicy Bypass -File RUN\node.ps1 -Action Status
ssh PC-B powershell -NoProfile -ExecutionPolicy Bypass -File RUN\node.ps1 -Action Stop
scp -C PC-B:RUN/events.jsonl target/steam-lockstep-3a1/RUN/B/events.jsonl
# PC-C 同理；A 的 node.ps1 已在本机该轮目录 A 下。
```

Worker 在启动前检查残留测试进程、实际 EXE/DLL 哈希、AppID 文件，记录 Windows 用户/SessionId、Steam 进程和测试 PID；不会自动杀掉不属于本轮的残留进程。每轮新目录、新测试进程；这不等同于重启 Steam 客户端或清空 Steam 内部缓存。

报告独立输出 `lockstep_status` 与 `automation_status`；任一 FAIL 则整体 FAIL、报告器返回非零退出码。节点非零退出、SCP 错误、JSONL 截断都不能使已解析帧记录消失。日志缺失会导致自动化 FAIL，同时缺少的帧证据会使锁步 FAIL；不把缺失证据当成通过。

## 实测记录

2026-11-18，AppID 908660，A Host；同一 EXE/DLL，真实三个 Steam 账号。600 帧首轮运行 `lockstep-20261118T085514-3e592d45`：三端连续 0–599，每帧一次，三端内容完全一致，协议/自动化均 PASS，退出码均 0；无补帧请求、会话失败或 `!IsLocked()`。报告位于 `target/steam-lockstep-3a1/<run_id>/report.json`。

3600 帧首轮运行 `lockstep-20261118T090013-35e82e78`：三端连续 0–3599，每帧一次，三端内容完全一致，协议/自动化均 PASS，退出码均 0。B/C 分别实际收到 3600 个正式 Frame；Host 7200 次 SDK 发送均为 Ok，两个 accept 均为 true。两轮均无 SDK 发送错误、会话失败、补帧请求或 `!IsLocked()`。

| 目标帧数 | A/B/C 实际帧数 | 内容差异/缺失/重复应用 | 协议 | 自动化 |
|---|---|---|---|---|
| 600 | 600 / 600 / 600 | 0 / 0 / 0 | PASS | PASS |
| 3600 | 3600 / 3600 / 3600 | 0 / 0 / 0 | PASS | PASS |

两轮实际部署并核对相同构建：

```text
EXE SHA256 9C7551317BFD9A259A231239A07206ACF0755F4AF2EEAF0EF14F8157DA0A6113
DLL SHA256 EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75
Git commit 21f4851885280a59c96137bc074bc8fe1ca0c0d9，dirty（保留既有工作区改动）
```

后续 workspace 测试/构建可能重新链接 `target/debug/examples/steam_lockstep.exe`，Windows PE 二进制哈希也可能随重链接变化。上述验收针对每轮目录中实际部署的 `A/steam_lockstep.exe` 及 manifest，不能用可变 target 路径代替运行指纹。后续每次运行仍须重新记录并校验三端同一哈希。

Host 的首末帧间隔：600 帧 10.517 秒、3600 帧 63.491 秒，平均约 56.96 / 56.68Hz。当前以 `now + TICK` 调度且同步写诊断日志；**60Hz 是目标，不能声称已通过严格 60Hz 性能验收**。不同节点间的墙上时钟差未用于计算延迟。

3600 帧时 A/B/C 最大回调间隔分别为 95.790 / 82.923 / 89.613ms。C 在 seq=2158 前有一次约 277.6ms 的等待，随后连续应用恢复；无丢帧、跳帧或应用层补帧请求。它证明此次短等待可恢复，不证明主动丢包/补帧路径已验证。Host 的首帧等待恢复由第一个 `frame_applied` 表示；当前独立 `frame_progress_resumed` 事件只在 Client 消费路径记录。

最终结果与统计：`target/steam-lockstep-3a1/summary.json`。每轮 `executed-sources/` 保存与运行时 manifest 中 SHA256 一致的关键源码，`source-snapshot-verification.json` 全部匹配。600 帧之后仅给 SSH/SCP 增加 `-C` 压缩，未变更 Steam 程序。两轮最初自动生成的报告保留为 `report.initial.json`。

实测后补强了报告器的收尾分类：完整帧已经提交/消费后因 RELEASE 失败而触发的 `controller_stop`，归为自动化失败，不抹掉已完成的协议事实；同样事件若发生于完成前，仍为协议失败。补充结果文件完整性和本机接收先于应用的因果核查。使用最终报告器重新核验两轮原始日志，仍全部 PASS；最终 `report.json` 记录报告器自身 SHA256，`final-report-verifier.py` 保存该版本。没有因报告调整重新生成/修改原始 Steam 事件。

离线检查：正式 net 106 PASS / 0 FAIL / 19 ignored；Steam workspace 623 PASS / 0 FAIL / 71 ignored；Steam 全 workspace all-targets check 通过。新入口独立单测 2 PASS；新报告器 14 PASS；原阶段一报告器 7 PASS。详见 `target/steam-lockstep-3a1/validation/`。所有 ignored 数量均原样保留，没有用禁用测试制造通过。

不从本轮推导以下能力已验证：完整 World 确定性、离散技能语义、断线重连、快照/Resync、迁移、恶意消息实机注入或长期稳定性。授权与交错的离线 net 回归依然是独立证据。
