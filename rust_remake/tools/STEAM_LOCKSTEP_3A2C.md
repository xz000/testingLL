# Steam 3A-2C：内部网络诊断与审批时序

2026-11-18。本轮已捕获首次建连失败的明确 SDK 拒绝原因：A 收到 B/C 的内部请求时，仍在等待 SDR 网络配置，SDK 记录 `Auth not ready` 并忽略请求，没有向应用层派发 SessionRequest。尚不能解释该配置 HTTP 请求长时间无响应的环境或服务端根因，也不能把本轮原因追溯认定为所有历史失败的原因。

审批审计见 [STEAM_LOCKSTEP_3A2C_APPROVAL_AUDIT.md](STEAM_LOCKSTEP_3A2C_APPROVAL_AUDIT.md)。完整诊断和原始记录位于 `target/steam-lockstep-3a2c/`，没有覆盖 3A-2、3A-2B 的日志或报告。

## 实测结果

三轮都使用 AppID 908660、相同 EXE、DLL、协议和超时。未改变任何网络配置，没有加入应用重试或自动重连。SDK 原有内部请求重传、配置下载重试，以及正式传输原有 AUTO_RESTART_BROKEN_SESSION 均保留；因此不能宣称底层没有重试。

| run_id | 模式 | A/B/C 实际帧数 | 锁步 / 自动化 | 说明 |
|---|---|---|---|---|
| lockstep-20261118T131022-e71def4c | none | 600/600/600 | PASS / PASS | 逐帧一致 |
| lockstep-20261118T131251-2ff9192f | drop-c-200-once | 600/600/600 | PASS / PASS | 恰好一次拦截、一次 ReqFrame(200)、一次补发 |
| lockstep-20261118T131422-bf56d599 | drop-c-200-once | 0/0/0 | FAIL / FAIL | 首次建连失败，未进入注入；不是补帧失败样本 |

第三轮的 automation FAIL 包含三端应用退出 1 和控制器观察到节点失败；SSH/SCP 本身全部成功，原始证据完整。保持原报告判定，没有把 0 帧或未触发注入改成 PASS。第三轮取得有效失败现场后停止；总计一次对照、两次注入尝试。

EXE SHA-256：`C4FB22D0E94253A13008DEA625A687B3DC694CA6C4D593C9623BB2DFB969C029`。

Steam DLL SHA-256：`EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`。

HEAD：`21f4851885280a59c96137bc074bc8fe1ca0c0d9`，工作区有历史及本轮未提交修改，不能只用 HEAD 代表构建。每轮 manifest 包含 14 个源码 SHA，启动前已保存逐文件校验的 executed-sources/；各端 artifacts.json 证明 EXE/DLL 相同、AppID 正确、无旧测试进程。

## 首次建连失败：逐节点事件链

以下所有秒数都来自对应节点自己的单调时钟。SDK debug 采用 callback_mono_us；其他事件采用写出 mono_us；不计算跨机器单向耗时。

| A 本机秒 | 事件 |
|---|---|
| 0.099 | Relay Waiting，network config 等待 api.steampowered.com 的 GetSDRConfig，only-if-cached attempt #1 |
| 3.681 | ARMED，应用回调/接收循环已运行；没有要求 Relay 就绪 |
| 6.799 | 观察到 GO |
| 8.528 | SDK 收到 B 的内部连接请求；明确忽略，原因 Auth not ready，附仍未完成的配置请求 |
| 9.821 | SDK 同样忽略 C 的内部连接请求；之后持续收到并忽略 B/C 请求 |
| 41.800 | no_frame_progress_35s，进入原有 45 秒诊断窗口 |
| 49.432 | SDK 忽略 C 的另一个信令：unknown remote connection；不据此推断全程无信令 |
| 54.778 | SDK 报配置 attempt #1 无服务器响应，内部重试 |
| 54.871 | 状态查询看到 attempt #2，仍 Waiting |
| 57.665–57.666 | SDK 取得配置 revision 1794268433；AuthStatus OK，开始测 ping |
| 57.673 | 状态查询变为 Attempting / config OK |
| 64.654 / 64.658 | SDK / 状态查询确认 Relay Current，ping location 可用 |
| 86.835 | 诊断结束，应用 FAIL；没有向 B/C 发出 Frame，也没有任何 Transport 收包 |

A 全程没有应用层 SessionRequest/accept，也没有可供 GetSessionConnectionInfo 查询的已接受会话（两端均 None）。这与 SDK 内部已经收到信令不矛盾：请求在应用回调之前就被 SDK 忽略了。BLoggedOn 的 345 个采样均 true。

| B 本机秒 | 事件 |
|---|---|
| 0.185 | AuthStatus OK；配置已成功取得并开始测 ping |
| 4.238 / 8.693 | ARM / GO |
| 7.442 | Relay Current |
| 8.699 | 首次向 A 发送 Input；SDK 返回 OK；之后共 1984 次传输发送均被接受入队 |
| 18.699 | 首次 SessionFailed，5003，Timed out attempting to connect |
| 28.697 / 38.711 / 48.725 | 后续失败回调；原有 AUTO_RESTART 标志及连续输入产生新的连接 ID，未加入新的应用重试 |
| 43.694 / 88.727 | 应用超时并诊断收尾 / 退出 1 |

| C 本机秒 | 事件 |
|---|---|
| 0.118 | AuthStatus OK |
| 3.617 / 9.044 | ARM / GO |
| 9.047 | 首次向 A 发送 Input；共 1997 次传输发送均被接受入队 |
| 10.055 | Relay Current；在首次发送后完成测 ping，不能将 Current 作为本轮既有发送前提 |
| 19.048 / 29.059 / 39.064 / 49.077 | SessionFailed，全部 5003，Timed out attempting to connect |
| 44.045 / 89.077 | 应用超时并诊断收尾 / 退出 1 |

B/C 对 A 只有 Connecting / ProblemDetectedLocally，未观测到 FindingRoute；失败的瞬时状态来自完整回调信息，250ms 采样可能漏过短暂状态。可靠队列最大分别 19312/19346 bytes，sent_unacked_reliable 始终 0，收发速率 0、ping -1。queue_time=INT64_MAX 是未知/未就绪的特殊值，不能解释为真实等待时长。B/C 的后端在线采样均 true。

B↔C 本轮不发应用消息，只查询状态，两端 None；不能声称本轮 B↔C 通信成功或失败。A↔B 和 A↔C 都受 A 的本地配置/Auth 准备阻塞影响；B/C 自己的 Relay 已能就绪。

三端均没有 Steam 后端 Connected/Disconnected/Failure/IPCFailure 回调，没有 ACK 断言，没有 !IsLocked()。这次首次建连失败不同于旧 seq=218 的运行中后端断开和 ACK 断言，不合并为同一根因。

控制器在本机 98.823s 观察到 A 退出，98.825s 进入诊断窗口，144.335s 结束，144.338s 才开始 cleanup。此时三端自身已经完成诊断并退出；控制器没有提前 stop，SSH/SCP 无非零退出。

## 成功轮对照及补帧

对照轮 A 约 2.495s 遇到一次配置 HTTP 504，3.726s AuthStatus OK，最终成功建立 SDR/ICE 路由。有效注入轮 A 约 7.006s 也遇到 HTTP 504，13.025s AuthStatus OK，最终成功。因此“看到一次 HTTP 504”不能单独判定会话一定失败；持续阻塞是否覆盖整个首次建连期限才是本轮关键区别。A 使用 api.steampowered.com，B/C 日志使用 api.steamchina.com 加 realm=steamglobal，仅记录这一差异，未改变端点、代理或 Steam 配置。

有效注入轮的节点本机时间：

- A：18.652498s 拦截首次 A→C Frame(200)，18.686285s 收到正式 ReqFrame，18.686817s 正式缓存补发。
- B：19.554822s 正常应用 200。
- C：18.985434s 收到 201，18.985956s 记录请求；实际 SDK 调用窗口为 18.985828–18.985842s；18.994447s 收到补发，18.994617s 应用 200。
- C 请求日志至应用 8.661ms；只有一个请求，无法给出请求间隔分布。三端 0–599 全部相同，各应用一次。

成功轮 debug 明确出现 finding route、Requesting session、Selecting primary/backup，以及 P2P SDR 或 P2P ICE connected。失败轮 A 明确收到信令但因 Auth 未就绪而忽略；没有证据证明曾进入可用路由建立阶段。Msg 等级不是完整抓包，不保证显示全部信令、路由候选、直接 IP 或每个 ACK，不能用缺少某条 debug 证明底层从未发生该行为。

## 当前正式调用链与 Relay 初始化

`SteamSession::init` → `SteamTransport::init` → steamworks `Client::init_app`，注册会话及后端回调；Lobby 由 SteamSession 创建/加入并校验真实 SteamID。测试将 transport 交给正式 HostLockstep / ClientLockstep，经 Observed 装饰器记录调用，可靠发送仍为现有 channel 0 和原有 flags。统一接收分派、授权及补帧缓存均未改。

workspace 生产和测试代码都没有显式调用 InitRelayNetworkAccess 或 CheckPingDataUpToDate，也没有等待 Relay 就绪。当前 SDK 的 InitRelayNetworkAccess 内联为 CheckPingDataUpToDate(1e10f)；本轮没有加入其中任何一个。

官方接口说明未显式初始化时会在首次需要 Relay 的功能中延迟初始化。但本轮第一次状态观测就已处于配置下载中，不能声称一定是第一次 SendMessageToUser 才启动下载，也不能从日志确定是哪一个 SDK 内部入口启动了下载。新增 getter 没有主动请求刷新或更改网络策略。

## SDK 绑定核对

检查的是本机 Cargo Registry 的 steamworks 0.13.1、steamworks-sys 0.13.0/raw-bindings，对照其 windows_bindings.rs 与实际 isteamnetworkingutils.h / steamnetworkingtypes.h。

- 使用已生成 SteamAPI_SteamNetworkingUtils_SteamAPI_v004 和 SteamAPI_ISteamNetworkingUtils_SetDebugOutputFunction。
- FSteamNetworkingSocketsDebugOutput 为 `Option<unsafe extern "C" fn(ESteamNetworkingSocketsDebugOutputType, *const c_char)>`。回调赋给该别名进行编译期签名校验，没有手写导入声明、转型或 transmute。
- 等级实际枚举 None=0、Bug=1、Error=2、Important=3、Warning=4、Msg=5、Verbose=6、Debug=7、Everything=8；本轮只设 Msg=5，没有先开 Everything 再过滤。
- Relay 状态读取实际字段 m_eAvail、m_debugMsg、m_eAvailNetworkConfig、m_eAvailAnyRelay、m_bPingMeasurementInProgress；GetLocalPingLocation 返回年龄，负数表示无可用位置。
- 这个 SDK 没有 IsPingMeasurementInProgress 函数；没有捏造 FFI，使用上述状态字段。
- Relay 回调使用现有 safe RelayNetworkStatusCallback 类型，仅排入通知，主线程查询当前状态，不访问 private Rust layout。通知时间与之后查到的状态分别记录，不声称保存了每个过渡状态的原始 callback payload。
- 备用子系统配置核对：AckRTT=13、PacketDecode=14、Message=15、PacketGaps=16、P2PRendezvous=17 均 connection/int32；SDRRelayPings=18 为 global/int32。以 SDK 头文件为准，生成绑定的若干注释误写为 global。本轮没有设置这些配置。

官方依据：[Steam Networking Utils](https://partner.steamgames.com/doc/api/ISteamNetworkingUtils?l=english)。其说明要求回调快速、线程安全且不得调用其他 Steamworks API；详细 ABI 与字段按本机头文件校验。

## 线程安全与日志语义

新增 network_debug.rs 仅由 steam_lockstep example 引用。进程级静态 Sink 保存生命周期，不引用 Rc 日志器。SDK 回调入口记录 Instant/SystemTime，立即复制 C 字符串；使用预分配 1024 条 VecDeque、4MiB 字节预算及 Mutex::try_lock，满、竞争、分配失败分别计数，不等待互斥锁，不写盘，不调用 Steam API，不保留 SDK 指针。复制仍使用普通分配器，不能声称硬实时或完全无内存分配。

主 API 线程每轮最多取 64 条，统一写 JSONL。退出时在 SteamTransport 释放前注销 debug function 并排空队列。静态存储不释放，避免在途回调访问已释放内存。既有原始 stdout/stderr 捕获方式保持不变。

每行保留 run_id/node/SteamID；debug detail 包含 level、原文、callback_mono_us、callback_utc_unix_ms、callback_to_log_us。行本身 mono_us/utc_unix_ms 是写出时间；非 UTF-8 原文另保留 bytes hex，不静默丢字节。Relay 约 250ms 观测，另在初始化后、Lobby、READY、GO 观察后且首发前、每个对端第一次发送前后、SessionRequest/accept 观测后、SessionFailed 和诊断窗口中采样。没有在 SDK debug 回调内查询状态。

## 验证与开销

- example 离线测试：11 PASS / 0 FAIL / 0 ignored，其中新增队列和回调安全性测试 5 条。
- 逐帧报告器：22 PASS。
- 完整 net：106 PASS / 0 FAIL / 19 ignored，保留原有 ignored 审计，没有隐藏新失败。
- debug 构建成功；仅有既有 incremental hard-link 回退及 net 测试 unused 变量警告。
- 三端 PowerShell AST 检查通过；三轮各端哈希、AppID、旧进程检查、14 份执行源码快照均通过。
- 9 份 JSONL 无时间倒退，无 GO 前测试发送，诊断队列所有丢弃计数为 0，结束时为空；观测到的单次队列回调最大耗时为 14μs。

| 场景 | A/B/C 回调循环最大间隔（ms） |
|---|---|
| 旧 3A-2B 最终对照 | 87.011 / 96.493 / 76.019 |
| 本轮对照 | 92.243 / 80.418 / 83.030 |
| 本轮有效注入 | 204.585 / 84.936 / 103.985 |
| 本轮建连失败 | 98.377 / 87.004 / 68.448 |

对照没有显示明显的新增持续停顿；单次最大间隔受 Windows 调度和 SDK 锁影响。有效注入 A 出现一次约 205ms 最大间隔，不能宣称诊断完全没有性能影响；没有受控性能基准可以证明差异因果关系。这个量级不足以解释失败轮约 55 秒的配置等待，且失败轮队列无丢弃、回调持续执行。

两次成功轮三端在退出附近各有原始警告（stdout/stderr 镜像，不能算两个独立断言）：Invalid pipe handle specified，以及 IPC call to IClientNetworkingUtilsSerialized::PostConnectionStateMsg failed to read result code。父捕获器读行时间接近 lobby_leave/函数返回，但不是断言发生精确时间。旧最终对照未见这一组；与新增 Utils/debug 使用或退出生命周期的关系未确定，未修复或抑制。它们不是 !IsLocked 或 ACK 断言，不作为本轮建连失败根因。失败轮没有这组输出。

## 修改范围与证据位置

- `net-steam/examples/steam_lockstep/network_debug.rs`：新增测试专用 callback/有界队列/Relay 观测及 5 条单测。
- `net-steam/examples/steam_lockstep.rs`：安装/释放 guard、主线程 drain、阶段观测、首次 SDK 发送前后采样。
- `net-steam/examples/steam_lockstep/diagnostics.rs`：复用文本转换函数，失败回调处理后补 Relay 观测。
- `tools/steam-phase1.ps1`：新增 controller entry 观测、network_debug 源码哈希、启动前源码快照、回收 Worker 日志。既有控制屏障/失败/诊断窗口未改。
- `tools/steam-phase1-node.ps1`：新增 Worker 脚本时间及捕获器调用前后观测，不改启动或 SDK 参数。
- `tools/steam-3a2c-timing-audit.py`、`tools/steam-3a2c-summary.py`：离线证据提取，不替换实验原判定。
- 本文与审批报告：结论、时序、边界及操作方法。

输出捕获器 C#、正式 net/lockstep.rs、proto.rs、SteamTransport、SteamSession、已有后端诊断、Cargo.lock 均与本轮保存的 3A-2B 基线 SHA 相同。未修改 SDK、Proxifier、系统网络、正式协议和输入生成逻辑，没有提交或推送。

`target/steam-lockstep-3a2c/summary.json`、`integrity-check.json`、`historical-timing-audit.json` 汇总结果。每个 run 下保留 manifest、report、controller/controller-events、executed-sources，以及 A/B/C 原始 events.jsonl、console.log、stderr.log、output-capture.jsonl、worker-events.jsonl、artifacts.json、result.json、exit.txt。

保留基线：`baseline-3a2b/`、`baseline-sha256.json`，原 3A-2B 审查 ZIP SHA 仍为 `1A1E3B7C572923DD5E65BB8F4BD578E38751916C29247E55C8EC8EC48B48E5F2`。本轮差异另见 diagnostic-changes.patch，避免与工作区已有历史改动混淆。

## 结论与后续

已定位本轮首次建连失败层级：A 的 SDR 配置获取阻塞 → Auth 未就绪 → SDK 主动忽略已到达的内部 P2P 请求 → 没有应用 SessionRequest/accept → B/C Connecting 超时。不能再将“没有应用回调”等同于“没有收到内部信令”，也不能归因于 Lockstep 分派误吞。

没有可证明 Codex 审批延迟造成这些建连失败的证据；历史精确审批时间不可获得。旧 seq=218 的运行中断线仍是独立未解释问题。

尚缺 A 的配置请求网络事务证据：SDK/Steam 客户端究竟哪个进程执行 HTTP、DNS/连接/TLS/HTTP 各阶段耗时、远端 HTTP 响应来源、客户端缓存与 only-if-cached 的具体路径。现有 Msg 回调只给出请求开始/终止摘要，不能区分 Valve 服务、Steam 客户端内部事务或本机网络路径。未进行端点探测、抓包、代理开关或网络设置修改。

下一步宜先保存与本轮时间对应的 Steam 客户端 HTTP/连接诊断（排除凭据），必要时短时提高 P2PRendezvous/SDR 的日志等级；不需要继续盲目增加重复轮次。之后若要验证主动 Relay 初始化/独立 readiness 等待能否改善启动，应作为明确改变实验条件的独立方案，保留当前冷启动结果，不能把新的等待机制当成本轮已完成的修复。本轮没有实施这些行为变化。

复现命令（每条均为自主完成的整轮控制脚本；本轮限定次数已执行完毕）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2c
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode drop-c-200-once -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2c
```
