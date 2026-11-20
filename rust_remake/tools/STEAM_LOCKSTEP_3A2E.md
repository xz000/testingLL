# Steam 3A-2E：Authentication gate-only 对照

日期：2026-11-18。run_id 使用 UTC。所有秒数均为各节点进程自己的单调时间，不能跨机器相减。

## 实际结果与范围

完成了两轮无故障实机实验，三端每轮均完成 600 帧，逐帧内容一致，且每帧恰好应用一次。第一轮整体 PASS；第二轮锁步 PASS、自动化 FAIL：A 在 RELEASE 后退出码为 1，缺少最终 result.json 和 result 事件。没有将该轮算作无条件成功。

两轮的六个节点进程都没有显式调用 InitAuthentication，均实际查询到 Current 并收到 Current 回调，之后才进入本端 Lobby、ARM、GO 和发送测试数据。没有 Auth not ready。结果支持：在本环境、现有 Steam 初始化及观测路径下，不依赖显式 InitAuthentication 也能达到 Current，门控可以推迟 P2P 直到认证就绪。这不证明查询完全没有 SDK 内部副作用，也不证明所有网络故障已解决。

按“两轮均成功后才进行故障注入”的条件，本轮没有执行第三轮 Frame(200) 注入。没有通过重跑覆盖第二轮失败，也没有复用 3A-2D 的注入 PASS 作为本轮结果。因此本轮补帧回归实测为 **NOT_RUN**，两轮完整成功的条件尚未满足。

| run_id | 模式/注入 | A/B/C 帧数 | Lockstep | 自动化 | 整体 |
|---|---|---:|---|---|---|
| lockstep-20261118T144645-b48a3830 | auth-gate-only / 无 | 600/600/600 | PASS | PASS | PASS |
| lockstep-20261118T144814-7ffcfa41 | auth-gate-only / 无 | 600/600/600 | PASS | FAIL | FAIL |
| 未执行 | auth-gate-only / 单次 Frame(200) 拦截 | — | NOT_RUN | NOT_RUN | NOT_RUN |

两份原始 report.json 均由实际运行时报告器产生，后续分析没有重写判定。第二轮 A result 文件原本未生成，打包时不补造。

## 最小源码差异

本轮只修改四个现有测试文件，没有改正式 SteamSession、SteamTransport、Lockstep 或游戏模拟：

- `net-steam/examples/steam_lockstep.rs:170`：auth-gate-only 与 auth-prewarm 共用原有 90 秒认证等待循环；第 173 行仅 auth-prewarm 调用 `readiness::initialize`。gate-only 跳过该调用，第 180 行用真实 GetAuthenticationStatus 返回值等于 100 才通过。
- 同文件参数校验增加第三种模式；预检事件增加 mode/explicit_auth_init 描述字段，查询 stage 区分 gate-only，不改变观测结构、SDK debug 等级或采样/回调实现。
- `tools/steam-phase1.ps1:8`：允许第三种 AuthMode，沿用已有 config/manifest/节点参数传递和完整三机控制流程。
- `tools/steam-lockstep-report.py:179`：gate-only 必须没有初始化 attempt/result，必须有 Current 查询证据、预检通过且早于 ARM/Lobby；预检失败、尚无 GO/发送/应用帧时标为 Authentication preflight FAIL / Lockstep NOT_RUN。正常逐帧和身份校验不变。
- `tools/test_steam_lockstep_report.py:101` 起：新增七项回归，覆盖 gate-only 正例、禁止任一显式初始化事件、仅回调不能替代查询、Attempting 不算 Ready、帧缺失仍失败、预检失败分类和提前入房。

`readiness.rs`、`network_debug.rs`、`diagnostics.rs`、节点脚本和输出捕获器沿用原实现。Callbacks::pump 继续运行原 ManualDispatch；约每 250ms 的周期监测与预检查询均沿用原 auth-prewarm 路径，可能在同一周期相邻出现两次查询，并未新增一套回调驱动。Relay 只观测，无显式 InitRelayNetworkAccess，也没有 Relay Current 门控或无限重试。

原始 3A-2D 源码已在修改前保存至 `target/steam-lockstep-3a2e/baseline-3a2d/`，附 SHA-256。定向补丁随审查包提供；Git 完整补丁可能包含此前已有的无关修改，不能把它们归为本轮新增。

## 构建、身份与隔离

新增模式需要重新编译 EXE，无法复用 3A-2D 的相同二进制。两轮三端都使用本轮同一 EXE：

`C51E524DB9BF2FC9B98B34A80BDC14BB9A62697B26D708D8A2182E5C7D678B20`

DLL 沿用 3A-2D：

`EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`

AppID 908660，SteamID/账号、用户会话和网络环境沿用原配置。A/B/C 均验证真实 SteamID、玩家槽位与 Lobby owner；每轮 artifacts.json 核对本机 EXE/DLL/AppID、Steam SessionId 和旧测试进程。三端原有 Steam 客户端在 Session 1。未修改 Proxifier、Wi-Fi、防火墙或路由器。

HEAD `21f4851885280a59c96137bc074bc8fe1ca0c0d9`，工作区 dirty；每轮 manifest 的源码 SHA 和 executed-sources 是执行依据，不能仅凭 HEAD 代表构建。两轮都重启独立测试进程/使用独立 run 目录；未重启 Steam 客户端或清除 SDK/HTTP 缓存，因此缓存影响没有被隔离。

本次实际离线验证：报告器 **33 PASS**；steam_lockstep example **13 PASS / 0 ignored**；PowerShell 语法解析通过；dev 构建通过。构建保留一条既有 incremental cache hard-link 警告，回退为复制，不影响构建成功。没有重跑完整 workspace/net 测试，正式网络源码哈希与 3A-2D 基线一致。

## 新两轮初始化与首包时间线

Current 与 Attempting 取回调捕获/查询中最早的已观测时间；callback 是应用 ManualDispatch 分发时刻，不是 SDK 内部精确转变时刻。P2P 列为 net_tx 事件；真实 SDK 调用窗口在该事件 detail 中单独保留。没有跨机器时间相减。

| 轮/节点 | Init 调用数 | Attempting 首见 | Current 回调 | Current 查询首见 | SDR config 取得 | Relay Current | 首条 P2P |
|---|---:|---:|---:|---:|---:|---:|---:|
| 1/A | 0 | 0.086284 | 4.576686 | 4.612132 | 4.575454 | 10.556956 | 16.670461 |
| 1/B | 0 | 0.092233 | 0.691908 | 0.850055 | 0.690725 | 6.434390 | 14.165282 |
| 1/C | 0 | 0.082665 | 0.243880 | 0.336956 | 0.243779 | 6.823226 | 14.566573 |
| 2/A | 0 | 0.112063 | 4.455940 | 4.639748 | 4.454354 | 10.077203 | 15.684315 |
| 2/B | 0 | 0.091311 | 0.162002 | 0.345248 | 0.160442 | 6.236596 | 13.724490 |
| 2/C | 0 | 0.084101 | 0.152995 | 0.337395 | 0.152626 | 6.623453 | 14.427959 |

六端最初都是 Attempting / Requesting cert，随后 callback 与查询都 Current，预检通过早于入房和 ARM。没有把查询调用或单纯“非 Failed”当作认证成功。

A 的配置请求在 Auth debug 状态中首先出现：第 1 轮 0.089577s、第 2 轮 0.115854s，均 `Attempt #1 to fetch config (only-if-cached)`，URL 为原 SDK 选择的 api.steampowered.com/AppID908660。SDK debug 分别在 2.317296s、3.535897s 记录：

```text
SDR network config fetch attempt #1 failed.  HTTP 504.  .  Trying again.
```

随后分别在 4.575454s、4.454354s 取得配置，认证 Current 紧随其后。**这些是 SDK 自己的资源获取重试，不是测试程序补加的重试。** 日志没有给出下一次 HTTP 事务的精确起点，不能虚构 attempt #2 发起时间；配置取得的进程相对时间也不是单次 HTTP 请求耗时。

B/C 配置较早取得，没有观测到同类 fetch failure。完整配置/认证 debug 变化和全部 callback 在 comparison.json 与原始 JSONL 中。Auth Current 与配置取得时间接近，Relay Current 更晚，仍然不能将认证和 Relay 当作同一状态。

A 的 SessionRequest / accept（本机秒）：

| 轮次 | B 请求 / accept(true) | C 请求 / accept(true) |
|---|---|---|
| 1 | 13.657387 / 13.658258 | 15.035409 / 15.036350 |
| 2 | 13.550775 / 13.551962 | 14.840203 / 14.841042 |

B/C 是主动发送输入的客户端，没有入站 request/accept 记录是符合这两轮角色的。三端实际 net_rx / frame_applied 和正式来源校验均通过；B↔C 没有新增旁路通信，不将其列为独立直连验证。六端均无 Auth not ready、无负值认证状态采样。没有观察到不代表今后不可能发生。

## 与 3A-2D 比较

下表突出 A 的实际差异；其他节点和完整事件均保存在 comparison.json，包含 3D 的三个历史 run，不重新执行或改写历史结论。

| 实验 | A Init 次数 | A Attempting 首见 | A Auth Current | A SDR config | A Relay Current | A 首发 | Lockstep/自动化 |
|---|---:|---:|---:|---:|---:|---:|---|
| 3D observe-only | 0 | 0.094143 | 9.522872 | 9.521382 | 18.911560 | 11.884424 | PASS/PASS |
| 3D auth-prewarm 无故障 | 1 | 0.090361 | 4.467668 | 4.465621 | 10.463784 | 17.658198 | PASS/PASS |
| 3D auth-prewarm 单帧拦截 | 1 | 0.090862 | 42.249722 | 42.249638 | 49.492342 | 53.804143 | PASS/PASS |
| 3E gate-only 第 1 轮 | 0 | 0.086284 | 4.576686 | 4.575454 | 10.556956 | 16.670461 | PASS/PASS |
| 3E gate-only 第 2 轮 | 0 | 0.112063 | 4.455940 | 4.454354 | 10.077203 | 15.684315 | PASS/FAIL |

五轮均无 Auth not ready。两次 gate-only 均在没有显式 InitAuthentication 的情况下到达 Current 并完成真实锁步；在这些样本中显式初始化不是必要条件。与 3D 相比无法用秒数直接断言某模式更快：运行顺序没有随机化，Steam 客户端/配置缓存、网络资源响应和 EXE 重编译均需在解释中保留。observe-only 本身也通过过，本组没有重新捕获认证建连失败；不能估计稳定通过率或证明门控消除了历史失败。

GetAuthenticationStatus 只是观测返回状态，不能将“调用过查询”解释为初始化成功。SDK 内部何时开始隐式认证、查询是否影响 SDK 准备流程没有被本轮从闭源实现中隔离。被验证的是**现有监测路径 + 门控**能够在不显式 InitAuthentication 时工作。

## 第二轮 A 退出异常

该异常发生在帧同步完成之后，和认证预检失败区分记录。

A 本机事件顺序：

1. 4.455940s 认证 Current 回调，4.639748s 查询 Current，4.642009s 预检 PASS。
2. 11.979899s GO；26.201023s 已完成 600 帧。
3. 29.701326s lobby_leave；29.701494s readiness queue stats；29.701711s network debug queue stats（最后事件）。
4. Worker 的独立单调钟 30.458s 记录 capture_run_returned，保存 exit=1。A 无最终 result 事件/文件，无 Rust panic、ACK、Auth not ready 或其他 stderr 错误说明。

B/C 分别在各自 27.004205s、26.438833s 完成 600 帧，之后正常退出码 0 并生成 result。报告器保留三端完整帧事实，锁步 PASS、mismatch=0，自动化 FAIL。

控制器自身时钟：42.449s 开始 RELEASE；44.957s 记录 A exited 1；44.959s 开始 45 秒诊断窗口；90.487s 结束窗口；90.489s 才开始 stop/回收。因此不是控制器在帧完成前提前终止。正常 RELEASE 在三端 complete 后才发出。

从源码只能把异常定位在 `perform` 的收尾：debug.finish 的最后 stats 已写出，而 main 中 result 尚未写出；期间包含 Engine/Transport/Steam client 资源释放。不能仅凭最后一条日志精确断定故障发生在某个析构函数，更不能认定为认证失败或 SDK 根因。针对 A 退出附近的 Windows Application 1000/1001/1026 事件做了窄时间窗口查询，未找到 steam_lockstep 匹配项；这不证明未发生 native 终止。

可观测性限制：debug.finish 按原实现关闭内部 debug 输出，退出前最后阶段没有持续 SDK debug；无 native 调用栈或 dump 证据。后续若单独调查该问题，应只在测试入口增加 `perform` 返回前/后和 Transport 释放边界的最少诊断，配合进程退出证据。本轮未改生命周期或绕过退出错误。

## 完整性与交付

两轮六端原始 JSONL、stdout(console.log)、stderr、父输出采集、Worker、artifacts、exit、manifest、原始 report 和控制器事件均保留。A 第二轮 result.json 确认缺失并在完整性报告标记，不能填写为 PASS。所有 3,600 条逐帧记录保留，无日志摘要替代。没有 GO 前测试发送，源码快照哈希一致，诊断队列丢弃数为 0，回调最长间隔第一轮 A/B/C 为 85.528/91.357/82.271ms，第二轮 110.905/89.796/83.570ms。

`summary.json` 为本轮诊断汇总；`comparison.json` 包含历史对比；`integrity-check.json` 标记完整性与缺失；原始报告保持各自 PASS/FAIL。审查包还包含源码、相对 3D 的补丁、Git 状态、构建标识和离线验证范围。

没有新增真实 90 秒认证超时样本；此分支仅有报告器离线回归，不冒充实机验证。第三轮单帧恢复未执行，3D 的既有成功不能替代当前构建的注入验证。第二轮退出异常应独立调查后，再决定是否补做尚未执行的注入对照。

## 已执行命令

```powershell
cargo test -p net-steam --features steam --example steam_lockstep
python -m unittest discover -s tools -p test_steam_lockstep_report.py -v
cargo build -p net-steam --features steam --example steam_lockstep
# 以下完整控制器命令分别执行两次；不依赖测试期间分步人工控制。
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -AuthMode auth-gate-only -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2e
```

本轮没有提交、推送、破坏性 Git 操作或任何系统网络配置变更。暂不把 gate-only 纳入正式 SteamSession，也没有更改正式协议、可靠发送和重试策略。
