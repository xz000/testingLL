# Steam 3A-2D：Authentication 预热实机对照

日期：2026-11-18。所有 run_id 中的时间为 UTC，以下时间线均为各节点本机单调秒，不跨机器相减计算网络延迟。

本阶段三轮都完成三端 600 帧逐帧一致验证，锁步与自动化均 PASS。包括此前完成的 observe-only、一轮本次执行的 auth-prewarm 无故障对照，以及随后唯一一次单帧拦截实验。没有重复修改既有测试入口，没有修改正式 SteamSession、Lockstep、SteamTransport、SDK 或任何网络配置，没有提交或推送。

最有诊断价值的是注入轮：A 的认证约 42.250 秒才 Current，认证预检 42.302 秒通过，之后才进入 Lobby/READY/GO/P2P 流程，最终仍正常完成。没有 Auth not ready 被忽略请求的记录。这支持将认证准备阶段与开始后的帧超时分开，但不是显式初始化已修复问题的因果证明。

## 实现核对与信任边界

- 正式 `SteamSession::init` → `SteamTransport::init` → Rust `Client::init_app` → `Client::init` → `SteamAPI_InitFlat` / ManualDispatch 初始化。Rust 这些入口没有调用 InitAuthentication。NetworkingMessages002 获取、会话请求注册和 SDK 内部延迟准备仍按原实现执行，闭源 SDK 内部触发点无法从 Rust 源码唯一确定。
- 正式代码没有 Auth 状态门控；本阶段功能仅存在于 `net-steam/examples/steam_lockstep.rs` 和其子模块中。
- observe-only 不显式调用 InitAuthentication；auth-prewarm 在 Steam 初始化后的首次观测之后，显式调用一次现有 Sockets012 InitAuthentication。随后持续执行原 `Callbacks::pump`，约每 250ms 用 GetAuthenticationStatus 查询，只接受 Current=100。
- 每端先通过本地认证预检再创建/加入 Lobby，再进入 ARMED、写 ready 文件。控制器 WaitAll ready 后才发布 GO。因此唯一 run 目录中的三端 ready 均依赖各自已观测到认证 Current，不靠比较三台时钟实现屏障。
- 认证等待上限 90 秒，无显式再次初始化。未 Current 就不进入本端 Lobby/ARM/GO/P2P；控制器发现退出后进入既有诊断收尾。报告器将明确预检失败且所有节点未 GO/发送/应用帧的情况归类为 Authentication preflight FAIL / Lockstep NOT_RUN。
- 没有调用 InitRelayNetworkAccess 或 CheckPingDataUpToDate，没有等待 Relay Current。Auth 初始化本身可能涉及 SDK 共享依赖，不能将“未显式调用 Relay 初始化”描述为“SDK 内部 Relay 完全不受影响”。
- 认证和 Relay 都查询当前 SDK 生成结构中的 m_eAvail、m_debugMsg。认证回调使用实际 callback ID 1222 和生成类型；Relay 回调也保存完整生成载荷。回调复制到有界队列，主线程写 JSONL；无私有 Rust 结构转换或手写 ABI 布局。
- Current=100 才是 Ready；Attempting=3、Waiting=2、Retrying=-10 及其他状态都不算就绪。

现有入口：`net-steam/examples/steam_lockstep.rs::perform`、`readiness.rs::{install,sample,initialize,drain}`、`network_debug.rs::{Guard::install,relay}`；控制器 `tools/steam-phase1.ps1` 和节点 `tools/steam-phase1-node.ps1`。

SDK 依据：[ISteamNetworkingSockets](https://partner.steamgames.com/doc/api/ISteamNetworkingSockets?l=english#InitAuthentication)、[ISteamNetworkingUtils](https://partner.steamgames.com/doc/api/ISteamNetworkingUtils?l=english#InitRelayNetworkAccess)。以本机 steamworks 0.13.1 / steamworks-sys 0.13.0 的实际头文件及绑定为准。查询可能产生的 SDK 内部观测效应没有在本轮隔离，observe-only 代表“不新增显式初始化调用”，不承诺完全无扰动。

## 三轮实际结果

| run_id | 模式 | 故障注入 | A/B/C 帧数 | Lockstep / 自动化 |
|---|---|---|---|---|
| lockstep-20261118T135155-9f41d395 | observe-only | 无 | 600/600/600 | PASS / PASS |
| lockstep-20261118T140546-df18531f | auth-prewarm | 无 | 600/600/600 | PASS / PASS |
| lockstep-20261118T140821-685a764e | auth-prewarm | A→C 首次 Frame(200) 单次本地拦截 | 600/600/600 | PASS / PASS |

三轮 mismatch=0，每个 seq 0–599 都有三端原始内容及一次应用记录；不存在用 seed 本地伪造权威帧的替代路径。原 report.json 未被分析脚本重新生成或改写。

全程使用相同 EXE SHA-256：`9804DC0B44665DAAB1B8EB753D2BE306C3CF024767A889B57E8E63238AD85103`。

全程使用相同 Steam DLL SHA-256：`EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`。

AppID 908660，账号与电脑绑定不变，HEAD 为 `21f4851885280a59c96137bc074bc8fe1ca0c0d9`。工作区未提交改动很多，HEAD 不能单独代表构建；每轮 manifest 和 executed-sources 包含 15 份执行源码及 SHA。9 份节点 artifacts.json 均核对 EXE/DLL/AppID，无旧测试进程；三端用户和 SessionId 记录保留。

## A–E：初始化与首次建连时间线

Auth、Relay Current 取回调捕获时间与查询时间中最早的**已观测**值。普通状态回调的捕获时间是应用 ManualDispatch 分发时刻，不是 SDK 内部状态转变的精确时刻。SDK debug 有独立 callback_mono_us，行 mono_us 是日志写出时刻。首次发送列采用 net_tx 行时间，真实 SDK 调用上下界另存于同一事件 detail。

| 模式/轮次 | 节点 | Auth 首次 Current | Relay 首次 Current | 首条 P2P 发送 | Auth not ready 条数 |
|---|---|---:|---:|---:|---:|
| observe-only | A | 9.522872 | 18.911560 | 11.884424 | 0 |
| observe-only | B | 0.600615 | 10.661676 | 10.085690 | 0 |
| observe-only | C | 0.142366 | 7.135375 | 10.527645 | 0 |
| auth-prewarm 对照 | A | 4.467668 | 10.463784 | 17.658198 | 0 |
| auth-prewarm 对照 | B | 0.667844 | 6.726755 | 14.845190 | 0 |
| auth-prewarm 对照 | C | 0.178851 | 6.414057 | 16.015087 | 0 |
| auth-prewarm 单帧拦截 | A | 42.249722 | 49.492342 | 53.804143 | 0 |
| auth-prewarm 单帧拦截 | B | 0.198711 | 6.227649 | 51.733777 | 0 |
| auth-prewarm 单帧拦截 | C | 0.116825 | 6.823249 | 52.627393 | 0 |

observe-only 的 A、B 首发时最近一次 Relay 查询仍为 Attempting=3，而认证均为 Current；最终正常连接。这直接区分两种 Ready，不能将 Relay Current 设为本轮实际隐含条件。auth-prewarm 两轮因认证等待和后续 Lobby/SSH 屏障耗时，首发时恰好都已 Relay Current；源码没有等待这个条件。

A 收到 SessionRequest 并 accept 的本机时间：

| 轮次 | 来自 B：request / accept | 来自 C：request / accept |
|---|---|---|
| observe-only | 9.595259 / 9.596041 | 11.074885 / 11.076026 |
| auth-prewarm 对照 | 16.473335 / 16.474073 | 16.474829 / 16.475572 |
| auth-prewarm 单帧拦截 | 52.323354 / 52.324068 | 52.978450 / 52.979190 |

六次 accept 都返回 true。B/C 是主动发起方，没有对应入站 SessionRequest 并不代表回调丢失；它们都通过真实 Steam Transport 收到 A 的帧，并推进至 599。各对端的 None/Connecting/FindingRoute/Connected 可观测状态变化、完整 SDK debug 原文均在 diagnostics-summary.json 和 events.jsonl 中。B↔C 未增加旁路测试通信，不能宣称本阶段额外验证了 B↔C 链路。

## 显式 InitAuthentication 与预检

六个 auth-prewarm 节点实例均恰好调用一次，调用前首次 GetAuthenticationStatus 已经是 Attempting=3 / Requesting cert；InitAuthentication 的返回值也均为 Attempting=3。没有证据表明显式调用才首次启动了认证。

无故障轮真实 SDK 调用所在窗口（本机秒）：A 0.091191–0.091340，B 0.083852–0.084014，C 0.071160–0.071273。该窗口含诊断调用前记录开销，不冒充指令级精确计时。其余调用窗口和返回原始枚举保留在每端 authentication_init_result 中。

| 轮次 | A 预检 PASS | B 预检 PASS | C 预检 PASS |
|---|---:|---:|---:|
| auth-prewarm 对照 | 4.620996 | 0.844025 | 0.326666 |
| auth-prewarm 单帧拦截 | 42.301552 | 0.341389 | 0.328701 |

认证 callback 与查询均实际捕获 Current。所有节点预检先于 ARM，控制器等全部 ready 再 GO；无任何 GO 前测试 P2P 发送。没有观察到认证 Failed、Previously 或 Retrying，不把“不见失败”作为成功判据。

## 配置获取与认证之间的关系

A 的 SDK `Got SDR network config` 分别出现在 9.521382s、4.465621s、42.249638s。完整时间线保留配置请求 Waiting、失败/重试摘要、AuthStatus 及 Relay ping 测量。

这三个值是从进程起点到 SDK 配置取得通知的时间，**不是 HTTP 单次事务耗时**。summary.json 另给出首次观测到配置未完成至 Got SDR 的区间；仍不能据此分解 DNS/TLS/服务器等待，也不能确定 only-if-cached 的客户端内部路径。

在这些样本里，配置可用与 Auth Current 通知非常接近，而 Relay Current 明显更晚。这支持“本环境的认证准备受配置获取等共享依赖影响”，不支持“两套 API 永远相同”或“配置完成必然保证认证成功”的推广。

与 3A-2C 的 57.7s 失败样本不同，本轮 A 在 42.3s 预检通过之后才开始后续控制流程。没有创建一个开始后 35s 的帧停滞窗口去覆盖前面的认证等待。不能通过跨机器时钟差计算这个作用，只按程序控制依赖及本节点时间判断。

## F–G：单帧丢失与恢复

拦截轮 A→B 正常，只有 A→C 首次 Frame(200) 被装饰器本地拦截一次，补发不被再次拦截：

- A：57.301201s 拦截；57.326308s 正式收到 ReqFrame(200)；57.326690s 从正式缓存补发。
- B：58.218567s 正常应用 200。
- C：57.566924s 先收到 201；57.567391s 记录 ReqFrame，实际 SDK 调用窗口 57.567220–57.567231s；57.577052s 收到补发；57.577706s 应用 200。
- C 请求日志至应用 10.315ms；请求到接收 9.661ms；Host 收请求到补发 0.382ms，均只使用本机时间。
- ReqFrame 恰好一次，真实补发一次。没有足够多个请求计算发送间隔分布，不能据此宣称调用次数节流不存在过度请求风险。
- 最终三端 600 帧逐帧一致，无跳帧和重复应用。

## 证据完整性及未验证项目

完整性校验位于 `target/steam-lockstep-3a2d/integrity-check.json`。检查三轮原始 report、manifest、三端 JSONL/stdout/stderr、父输出捕获、Worker 日志、result/exit/artifacts、控制器日志和源码快照。原始逐帧数据保留，无诊断队列丢弃，无 JSONL 时间倒退；SSH/SCP 无失败。

前置实现已经执行的离线验证为：example 13 PASS，报告器 26 PASS，net 106 PASS / 19 ignored，构建成功。本次执行前核对这些代码及现有 EXE 与 observe-only 归档完全相同，没有为本次实验重新改代码或替换构建。

本次没有实测 90s 认证预检失败路径，没有用真实失败证明其退出和 NOT_RUN 分类；该分类只有已有离线回归依据。没有新增完整 workspace 测试、网络抓包、gate-only 对照、显式 Relay 预热或认证降级恢复实验。

成功轮退出附近仍有 Invalid pipe handle / PostConnectionStateMsg IPC 断言，原文及父捕获时间保留。这不是 Auth not ready，也不是 ACK 断言；未修复、未压制，原因仍不确定。它们未造成这三轮输入内容不一致，但不能因此认定警告无害。

## 因果结论与后续建议

1. auth-prewarm 模式在这两轮成功，认证未就绪时没有提前发送实验数据；长达 42s 的准备仍能在预检阶段完成。
2. 两个变量同时变化：显式 InitAuthentication 与等待 Current。调用前认证已经 Attempting，不能把成功归因于显式调用启动得更早。
3. 本组 observe-only 也成功，样本量为一次对照、两次 auth-prewarm 实验，没有失败率估计或统计显著性依据。
4. 最合理的当前判断是：有界的就绪门控具有机制和实测支持；显式初始化的独立贡献未被隔离。尚不能宣布历史故障已修复，更不能覆盖旧 seq=218 的运行中后端断线问题。
5. 暂不修改正式 SteamSession。若后续需要决定是否正式加入 InitAuthentication，应优先增加“原有隐式初始化 + 只等待 Auth Current”的独立对照，区分调用和门控；此模式本轮未实现、未运行。
6. Relay Current 仍然是独立指标。认证正常但出现 FindingRoute/连接失败时，再按单独变量讨论 Relay 预热；不能把它混入本轮成功条件。认证 Current 也不能保证之后不会路由失败或认证降级。

## 执行命令

```powershell
# 已完成的 observe-only（本次未重复执行）
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -AuthMode observe-only -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2d
# 本次无故障对照，通过后才执行下条
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -AuthMode auth-prewarm -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2d
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode drop-c-200-once -AuthMode auth-prewarm -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2d
```

分析脚本 `target/steam-lockstep-3a2d/analyze.py` 只生成独立汇总，不重新生成 report.json。审查包 `testingLL-steam-lockstep-3A2D-review.zip` 包含实测报告、源码、相对 3A-2C 的差异、现有 Git 状态及完整三轮九端原始日志，排除 EXE/DLL 和编译缓存，保留其 SHA 标识。
