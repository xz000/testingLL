# Steam 3A-2B：后端与 P2P 同步诊断（2026-11-18）

本轮没有修改 net/src/lockstep.rs、net/src/proto.rs、game-core/src/netcode.rs、Steam SDK 或 Proxifier，没有推送。前三个文件以及 net-steam/src/session.rs 与 3A-2 有效失败轮归档的 SHA-256 相同。

## 实际实验（所有轮次保留）

为补齐故障收尾采样及修复回调日志时间倒退，经历三次诊断构建。共 3 轮对照、3 次注入尝试；没有增加注入次数，原始失败报告未覆盖。控制器离线 SSH mock 位于 validation/controller-fixture，不属于真实 Steam 轮次。

| run_id | 模式 | 构建 SHA 前缀 | A/B/C 帧数 | 结果 |
|---|---|---|---|---|
| lockstep-20261118T115624-6d74aab5 | none | DB0D0E55ECD8A8C2 | 600/600/600 | PASS |
| lockstep-20261118T115821-6f8d9a90 | drop-c-200-once | DB0D0E55ECD8A8C2 | 600/600/600 | PASS |
| lockstep-20261118T120119-b09162bf | none | A1E675330D6E3119 | 0/0/0 | FAIL |
| lockstep-20261118T120612-8066d14d | none | AE55E9DE832FB09A | 600/600/600 | PASS |
| lockstep-20261118T120725-d817b01d | drop-c-200-once | AE55E9DE832FB09A | 0/0/0 | FAIL |
| lockstep-20261118T121155-8d063412 | drop-c-200-once | AE55E9DE832FB09A | 0/0/0 | FAIL |

首轮对照和首轮有效注入使用相同 DB0D… 构建；有效注入只有一次 drop、一次 ReqFrame、一次缓存补发，C 请求至应用耗时 14.347ms，最终三端 0–599 一致。最终 AE55… 构建的对照通过，但其两次注入尝试均在首次会话建立阶段失败，未触发 Frame(200) 注入。不能把这两次计为补帧链路失败或最终构建补帧验收通过。

中间 A1E6… 对照轮为真实 0/0/0 连接失败，同时暴露诊断日志缺陷：把回调捕获时间用作晚写 JSONL 行时间，造成 B/C monotonic-clock 报错。已修复为行时间保持写出顺序，另存 callback_mono_us、callback_utc_unix_ms、callback_to_log_us；新增离线回归。该轮原始日志和原报告照常保留，未重写结论。

## 诊断实现与边界

- net-steam/src/steam_diagnostics.rs：现有回调处理器保留原服务器在线标志/刷新行为，增加有界事件副本。读取原始生成绑定中的 SteamServersDisconnected_t.m_eResult、SteamServerConnectFailure_t.m_bStillRetrying、IPCFailure_t.m_eFailureType；Connected 本来没有 EResult，明确为 null。失败回调立即复制完整 m_info，主 API 线程 run_callbacks 返回后立即查询当前状态，并附最近一次采样。避免注册第二处理器覆盖同一个回调 ID，也避免在 SDK 回调内重入查询。
- net-steam/examples/steam_lockstep/diagnostics.rs：使用已存在 raw bindings 调用 GetSessionConnectionInfo，读取安全封装未暴露的 debug/description/jitter 等字段；没有改 SDK、转型私有 Rust 结构或创建新会话。
- 每个已知对端约每 250ms 查询一次；每条记录实际采样间隔。失败后立即额外查询。m_usecMaxJitter 每次查询会重置高水位，失败查询也计入区间；-1 是不可用。None 的 info/realtime 为 null，不能当作队列 0。
- 新增 steam_backend_status，通过 BLoggedOn 记录初始及周期后端状态；callback_online_flag 仍是原应用标志，初始 true 本身不证明在线。后端事件观测时间是 API 分派回调时刻，不是 Steam 内部断线的精确发生时刻。
- Observed Transport 记录 recv 调用/错误、各端最后输入 sample_seq、最后收包/帧/应用时间、ReqFrame 和缓存观察值；Host 每 seq 增加 frame_generation_start，保留 net_tx 的调用时间窗口和已有 SDK 返回文本。sdk_result_ok_code=1 来自现有安全绑定 Ok→EResultOK 映射，不把入队当成功交付。
- 不修改正式 Lockstep，因此 pending_count 来自正式公开 getter；pending min/max、ReqFrame 目标、60 帧缓存命中是测试装饰器对当前固定 Host/无 Resync 实验的观察镜像，字段明确标注 observed，并核对 pending 数量。不能当作支持迁移/快照场景的正式内部状态访问器。
- 应用和连接快照正常阶段、完成等待阶段及故障后的 45 秒 drain 均持续采集；35 秒无进展判 FAIL 不变。drain 仍受原全局时间预算约束，不产生新输入、不增加应用重试或重连。原有可靠发送标志、AUTO_RESTART_BROKEN_SESSION 和原传输队列策略完全保留。
- tools/steam-output-capture.cs + node.ps1：原样分别保存 console.log/stderr.log，另存 output-capture.jsonl。captured_utc / capture_mono_us 是父进程实际读取回调的时间，有独立时钟原点，不是 SDK 断言发生时间。stdout/stderr 中重复的 SDK 输出分别保留，不重复加总断言。
- tools/steam-phase1.ps1：每次 SSH 记录阶段、开始/结束、耗时、退出码；失败整体仍 FAIL，进入 45 秒窗口后才清理。保留独立协议报告、三端原始日志和收集结果。

## 最终构建失败样本：120725-d817b01d

所有三端已完成身份、成员和 ARM/GO；SDK 接受 B/C 的输入，但三端 net_rx 都为 0，A 从未收到初始输入，故没有开始产帧。三端全部 BLoggedOn 采样为 true，无四类后端回调，无 ACK 或其他 SDK 断言。

| 指标 | A | B | C |
|---|---|---|---|
| 实际收包数 | 0 | 0 | 0 |
| 输入发送调用数 | 0（Host） | 1992 | 1984 |
| 可靠待发送字节峰值（到 A） | 无会话 | 19142 | 18938 |
| 已发送未确认可靠字节峰值 | 无会话 | 0 | 0 |
| 首次失败回调，本机单调秒 | 无 | 19.575144 | 20.135083 |
| 失败回调次数 | 0 | 4 | 4 |
| 回调循环最大间隔 ms | 87.983 | 85.567 | 68.108 |

B/C 的完整失败信息均为 state=ProblemDetectedLocally(5)、end_reason=5003、end_debug="Timed out attempting to connect"；A→两端查询均为 None，没有会话请求/accept 或数据收到记录。B/C 的 SDK 可靠待发队列分段增长，每次失败后当前查询中归零，不是全程单调增加；未确认字节始终为 0，ping/质量不可用、数据速率为 0。queue_time_us=INT64_MAX 是记录到的 SDK 原始值，不可解释成实际等待时长。

第三次注入尝试 121155-8d063412 同样 0/0/0、四次失败回调/客户端。B/C 待发峰值分别 19176/19074，未确认峰值仍为 0；回调 debug 仍为建连超时。无后端回调、无 SDK 断言、BLoggedOn 全部采样为 true。

## 对八个问题的回答

1. 本轮未观察到 Steam 后端失联回调；最终构建失败轮 BLoggedOn 全部采样为 true。没有 Disconnected 回调，因此没有可报告的 m_eResult，不虚构 OK。初始两轮尚无 BLoggedOn 采样，不能补造历史状态。
2. 没有后端断开/恢复事件对，无法计算断线持续时间或恢复时状态。Connected/Disconnected/ConnectFailure/IPCFailure 的实机触发记录仍未验证；原始绑定解码及日志路径已有离线覆盖。
3. 失败时 A 的两个会话一直 None，而 B/C 到 A 为 Connecting 后失败；成功轮 A-B/A-C 建立 Connected。B-C 仅查询状态，始终 None，因为本阶段没有添加 B-C 消息流，不能称其连接成功或失败。
4. 失败发生在建立会话期间，待发约 19KB，未确认字节为 0；分段增长后随会话失败清零。不能用本样本证明已建立会话后的 ACK 丢失。
5. 失败轮从第一条应用消息起就没有交付；约十秒后出现建连超时回调。没有先发生的后端断开记录。只能给同节点的顺序，不跨机器时间相减。
6. 本轮真实实验没有重现 ACK 断言，无法回答旧 218 现场中它与断连的先后。采集器用合成原文 fixture 验证了完整文本及父进程读取时间保留，该 fixture 不是实际 SDK 故障。
7. 控制器未提前 stop：真实失败节点先完成自己的约 45 秒诊断收尾，控制器观察退出后再等待约 45 秒才清理；真实轮无 SSH 非零。mock SSH 255 单独验证等待 45018ms 后才进入清理，且报告保持 FAIL。不能宣称已在真实 SSH 中断时验证活跃 Host 的完整 45 秒生存。
8. 已定位新失败为正式 Lockstep 之前的首次 P2P 会话建立/交付失败，且伴随后端在线采样；还不能区分会话信令、路由、Steam 客户端环境或机器网络。新样本不是原 seq=218 的已建立连接中断，也不能解释旧 ACK 断言。

## 下一步所需证据

停止本轮重复实验。优先取得同一失败窗口的 Steam Networking 内部信令/路由调试输出、Steam 客户端连接日志，必要时对 A 采集受控网络跟踪，以区分“对端尚未向 A 完成信令”“A 收到了信令但没有建立会话”“路由协商未完成”。不应先改 Lockstep、扩大帧缓存、切换发送标志、强制预热或修改代理。若再次出现旧的中途停止/ACK 断言，当前捕获格式可关联父进程读取窗口，但 SDK 输出缓冲仍限制发生时间精度。

## 构建、回归和证据

- cargo build --offline -p net-steam --features steam --example steam_lockstep：成功。
- cargo test --offline -p net-steam --features steam --example steam_lockstep：6 PASS / 0 FAIL / 0 ignored。
- cargo test --offline -p net-steam --features steam --lib：15 PASS / 0 FAIL / 1 ignored。
- cargo test --offline -p net：106 PASS / 0 FAIL / 19 ignored。
- 逐帧报告器：22 PASS；原通信报告器：7 PASS。未执行无关 workspace 全量测试。
- Windows PowerShell 脚本解析、C# 编译、双输出捕获/退出码 fixture、SSH 255 mock 收尾 fixture：通过。
- 编译仍有既有 hard-link cache、unused 警告；没有用 cargo fix 改动其他文件。

证据根目录：target/steam-lockstep-3a2b。summary.json 和各轮 diagnostics-summary.json 是新增离线诊断汇总；report.json 为当轮原判定。各节点包含 events.jsonl、console.log、stderr.log、output-capture.jsonl、artifacts.json、result.json、exit.txt；各轮 manifest 保存完整 EXE/DLL/source SHA-256 和 commit。三端每轮均部署相同 EXE/DLL，启动前无旧测试进程。

每轮 executed-sources 包含 13 个关键源码/配置文件，source-archive-verification.json 校验与 manifest 一致。早期两轮个别源码在后续诊断小改后按已知差异恢复打包副本，并逐字节 SHA-256 校验匹配，未改工作区或实验结果。

命令：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2b
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode drop-c-200-once -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2b
python target/steam-lockstep-3a2b/analyze-diagnostics.py
```

官方依据：https://partner.steamgames.com/doc/api/ISteamUser 与 https://partner.steamgames.com/doc/api/ISteamNetworkingMessages；字段及 jitter 语义同时核对本地 steamworks-sys 0.13.0 的生成绑定/SDK 头文件，仅作只读参考。
