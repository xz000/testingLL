# Steam 3A-2F：gate-only 退出诊断与基线补测

日期：2026-11-18；run_id 为 UTC。以下事件时间均为各自进程单调秒，不能跨机器或跨进程起点相减。

## 实测结论

基线补测整体 PASS，满足条件后执行唯一一次 Frame(200) 拦截。注入轮补帧与三端 600 帧逐帧验证成功，但 B 在 SteamTransport 释放窗口退出码 1，整轮保持 FAIL。没有重复实验覆盖失败。

| run_id | 模式 | A/B/C 帧数 | Lockstep | 自动化/整体 | A/B/C 退出码 |
|---|---|---:|---|---|---|
| lockstep-20261118T151512-3cc3de5f | auth-gate-only，无注入 | 600/600/600 | PASS | PASS/PASS | 0/0/0 |
| lockstep-20261118T151732-7904b50b | auth-gate-only，单次拦截 A→C Frame(200) | 600/600/600 | PASS | FAIL/FAIL | 0/1/0 |

六个进程均零次显式调用 InitAuthentication，实际 Current 查询和 Current 回调均存在，无 GO 前测试发送，无 Auth not ready，每个 seq 0–599 恰好应用一次。正式 SteamSession、SteamTransport、Lockstep、认证策略和网络配置均未修改。

关键新证据：失败 B 先记录 debug_finish_end，再记录 engine_drop_begin、steam_transport_drop_begin，随后进程结束；没有 steam_transport_drop_end。可将这一次异常缩小到 SteamTransport 析构开始至后置标记之间，不能再把它笼统归为 Lobby 退出或 debug.finish 未返回。

尚无调用栈、native dump 或 SteamAPI_Shutdown 内部的前后钩子，因此不能确定该窗口内具体哪一步终止，也不能直接认定 SDK 缺陷。3E 的历史 A 失败仍按原证据保留；本次 B 的定位不能追溯性证明历史 A 的精确死点相同。

## 退出调用图与所有权

```mermaid
flowchart TD
    M[main 调用 perform] --> P[600 帧完成后等待 RELEASE]
    P --> T[teardown_begin]
    T --> L[leave_lobby_begin / leave_lobby / leave_lobby_end]
    L --> D[debug_finish_begin / Guard.finish / debug_finish_end]
    D --> E[engine_drop_begin / drop Engine]
    E --> O[HostLockstep 或 ClientLockstep 的首字段 transport]
    O --> G[Observed.debug 的 Guard.drop]
    G --> B[steam_transport_drop_begin]
    B --> S[SteamTransport 首字段 client 释放 Arc Inner]
    S --> I{最后一个强引用?}
    I -->|是| A[Inner.manager 的 Manager.drop 调用 SteamAPI_Shutdown]
    I -->|否| R[仅减少强引用，Shutdown 延后]
    A --> C[Inner 其余字段和 SteamTransport 其余字段释放]
    R --> C
    C --> Q[steam_transport_drop_end]
    Q --> EE[engine_drop_end]
    EE --> PR[perform_returning]
    PR --> MA[main_after_perform]
    MA --> RE[result 事件和 result.json]
```

实际源码依据：

- `net-steam/examples/steam_lockstep.rs:130` 的 Engine 持有 HostLockstep/ClientLockstep。两者的 `transport` 都是首字段，见 `net/src/lockstep.rs:89` 和 `:1329`；没有自定义 Drop 改写释放行为。
- `Observed` 原有字段依次为 debug、first_send_peers、steam、log、drop_once、app。本次仅在 steam 前后插入日志 DropEvent，没有重排任何原字段，也没有引入额外 Steam Client 强引用。Rust 结构体字段按声明顺序释放，局部变量按作用域规则逆序释放，参见 [Rust Reference](https://doc.rust-lang.org/reference/destructors.html)。
- `SteamSession::into_transport`（`net-steam/src/session.rs:1212`）移动 transport；Session 其余字段在消费时释放，测试没有继续保留第二个 Session。`SteamSession` 表和 Lobby 状态不额外保存 Client。
- `SteamTransport`（`net-steam/src/transport_steam.rs:36`）没有自定义 Drop，首字段为 `client: steamworks::Client`，后面才是诊断队列、callback_handles、待发送和接收缓存等。
- 当前实际绑定 `steamworks-0.13.1/src/lib.rs:88`：Client 持有 `Arc<Inner>`，clone 增加强引用。`:100` 的 Inner 首字段 manager，其后是 callbacks 和 networking_sockets_data；`:566` 的 Manager::drop 在 Client 模式调用 SteamAPI_Shutdown（`:571`）。最后一个强引用释放触发此链，并不是 main 退出时才固定发生。SteamAPI_Shutdown 的资源关闭语义见 [Steamworks 文档](https://partner.steamgames.com/doc/api/steam_api#SteamAPI_Shutdown)。
- `matchmaking()`、`networking_messages()` 等接口对象临时持有 Inner 强引用；测试没有把这些临时接口保存到收尾之后。`SessionRequest` 也持有短期强引用，但本实现 callback 中 accept 消费请求，回调返回前释放；builder 持有 Weak，不形成长期强引用环。审计未发现测试额外保留的 Client clone；没有访问或修改私有 Arc 计数来伪造证明。
- `steamworks-0.13.1/src/callback.rs:157` 的 CallbackHandle 持有 Weak<Inner>。Drop（`:162`）能升级 Weak 时，从 Rust callback map 删除对应 ID；这里不是调用 native SteamAPI_UnregisterCallback。若 client 已是最后强引用而 Inner 已释放，Weak 升级失败，handle drop 不再操作 map。Inner 的 callback map 本身也会释放闭包。NetworkingMessages 的会话请求注册有被 forget 的 handle，但 handle 内是 Weak；builder 同样是 Weak，不保活 Client。
- 本程序注册的闭包持有诊断 Arc/Atomic 或 Lobby 结果槽，不持有另一个 Steam Client。Callbacks 统计器也只保存时间、计数和 JSON，不保活 Steam。
- `network_debug.rs::Guard::finish` 先 stop，停用 SDK debug 回调，再 drain 有界队列并写统计。Guard.drop 再执行 stop 时 AtomicBool 已为 false，不重复调用 SDK。Observed 中 Guard 先于 SteamTransport 释放，且整个对象没有最后再调用已关闭 Utils 的自定义 Drop。

`session.rs:655` 的既有注释明确指出最后一个 Client 释放会调用 Shutdown，并提到关/重开附近的 IPC 断言。它支持检查这条生命周期，但注释不是当前异常的调用栈。本测试每个进程只初始化一次；不能把注释描述的关/重开现象直接等同于本次 root cause。

## 为什么 main 可能没有写 result

原代码的末尾为 debug.finish(log); result。Rust 先准备返回的 Result，退出 perform 作用域时仍会析构 Engine；只有这些操作完成，main 才获得返回值。普通 Err 分支在 main 也会先写 result，再显式 exit(1)，因此历史 A 的“没有 result”不能仅用 Result 为 Err 来解释。

本轮在正常收尾处显式 drop(engine)，只把原隐式析构边界变为可观测的显式边界；没有泄漏对象、保活 Client、增加重试、跳过 SDK 关闭或强制成功退出。字段哨兵在 SteamTransport 前后自动写日志，包围其完整 Rust 析构，包括首字段 Client 的释放。

限制：这些事件不是 SteamAPI_Shutdown 函数内部钩子。缺失后置标记意味着该边界没有被观察到完成；仍需 native 调用栈或更底层退出证据才能确定 Shutdown 是否已进入/返回，以及是否发生 native termination、外部终止或其他异常。不能把 transport_drop 耗时标成精确 Shutdown 耗时。

## 最小代码变更与验证

唯一修改的现有源码是 `net-steam/examples/steam_lockstep.rs`：

- `DropEvent` 与 Observed 前后字段哨兵（约 `:68`、`:72`），只持有 SharedLog。
- 构造时添加两个哨兵（约 `:235`），不改真实 SteamTransport。
- 约 `:317` 起加入 teardown、leave、debug.finish、显式 engine drop、perform 返回事件。
- main 在 perform 返回后立即加入 main_after_perform（约 `:352`）。

所有其他既有生产/诊断/控制器/报告器源码与本次保存的 3E 基线 SHA 一致。新事件通过现有 JSONL 记录器写出并 flush，包含 UTC、单调时间、run_id、身份及构建标识。没有加吞异常逻辑。

实际执行：example 13 PASS / 0 ignored；报告器 33 PASS；dev 构建通过。保留既有 incremental cache hard-link 警告，不影响成功构建。本轮没有改正式协议，未重跑完整 workspace/net 测试。

三端同 EXE SHA-256：`B0800A3A0AF38027BC35855FA520CB3351E52FB0E6F3900947CEFC312C0F9C34`。

DLL SHA-256：`EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`，与前阶段一致。AppID908660，账号、用户会话、网络及 Proxifier 均不变。每轮独立 run 目录与新进程，三端 artifacts 验证无残留测试进程。

## 新增 teardown 时间线

所有列只比较同一行节点自己的单调时间。完整十三个收尾事件见 teardown-summary.json。

| 轮/节点 | debug_finish_end | engine_drop_begin | transport_drop_begin | transport_drop_end | engine_drop_end | main_after_perform | exit |
|---|---:|---:|---:|---:|---:|---:|---:|
| 基线/A | 27.798159 | 27.798291 | 27.798421 | 28.204289 | 28.204509 | 28.204800 | 0 |
| 基线/B | 30.283995 | 30.284132 | 30.284278 | 30.652590 | 30.652762 | 30.653057 | 0 |
| 基线/C | 30.120501 | 30.120604 | 30.120708 | 30.407950 | 30.408085 | 30.408316 | 0 |
| 拦截/A | 31.969174 | 31.969299 | 31.969429 | 32.372183 | 32.372421 | 32.372708 | 0 |
| 拦截/B | 33.816365 | 33.816505 | 33.816642 | 未记录 | 未记录 | 未记录 | 1 |
| 拦截/C | 34.668630 | 34.668735 | 34.668842 | 34.952117 | 34.952249 | 34.952470 | 0 |

B 的异常前已经观察到 leave_lobby_end（33.815500s），也已观察到 debug_finish_end，所以这两次调用都已返回。Observed.debug.drop 在 steam 哨兵之前且 stop 已停用；其余 Engine 非传输字段又在 transport 之后。首个未完成的可观测范围是 SteamTransport 字段释放。

五个正常实例的 transport 析构区间约 283–406ms；异常实例没有 end，不填造耗时。

## Windows 与控制器退出证据

注入轮 B 的子进程 PID 为 11900（实机 run 目录 pid.txt，随后通过只读 SSH 查询保存）。Worker PID13400，capture_run_before 为 Worker 249ms，capture_run_returned 为 Worker 34391ms；这些是 Worker 的独立单调起点，不能与应用 33.816642s 直接相减。

节点 C# 捕获器原样使用 Process.ExitCode：成功 WaitForExit 返回时保存子进程真实退出码；父超时分支返回 124，Worker 异常分支为 125。本次是正常返回捕获器并保存 exit=1，不是这两个超时/脚本异常分支。B 没有 result.json 和 result 事件，没有捕获到 Rust panic 或退出阶段 stderr 原因。

控制器自己的时间：48.761s 发 RELEASE；52.398s 记录 B exited 1；52.408s 开始诊断窗口；97.891s 结束约45.468s窗口；97.892s 才开始 stop/回收。故 B 退出在控制器清理之前；也不是客户端未完成就发 RELEASE。之后 SCP 对 B/result.json 失败，是文件没有生成的后果，不将它冒充最初故障。

对 B 的 Windows Application 日志在 UTC15:18:15–15:18:30 做只读窄窗口查询，ID1000/1001/1026 中未找到 steam_lockstep 项，查询正常完成；未找到事件不证明没有 native 终止。B 的 PATH 也未发现 procdump/procdump64/cdb/windbg；没有安装软件或修改系统设置，未获得调用栈/dump。

正常退出实例仍保留 Invalid pipe handle / PostConnectionStateMsg IPC 断言；本次异常 B 的 stderr 没有对应退出断言。不能认为该断言必然导致 exit=1，也不能认为没有断言就排除 SDK 路径。SDK debug 按原行为在 debug.finish 停用，释放阶段没有内部 debug 连续记录；父进程 stderr 保持采集至子进程退出。

## 单帧补发事实与整体失败

仅当基线整体 PASS 后，才执行一次原有注入，没有重复拦截或改变缓存：

- A 本机：21.223839s 拦截 A→C 的首次 Frame200；21.250300s 收 ReqFrame200；21.250648s 正式缓存补发。
- B 本机：22.130380s 正常应用200；该节点不是拦截目标。
- C 本机：21.426104s 收201；21.426851s 请求200（真实 SDK 调用窗口21.426542–21.426557s）；21.434999s 收补发；21.435718s 应用200。
- 一次拦截、一次正式请求、一次 Host 补发、一次恢复接收；C 请求记录至应用约8.867ms。最终三端0–599逐帧一致，无跳帧/重复应用。

这证明本次补帧协议链路通过，不使进程退出失败变成整体 PASS。没有把它视为正式修复或系统稳定性证明。

## 完整性与下一步

target/steam-lockstep-3a2f 包含每轮原始 report/manifest/controller、三端 JSONL/stdout/stderr/捕获器/Worker/artifacts/exit，诊断汇总 summary.json、teardown-summary.json、完整性 integrity-check.json、前后进程检查和 Windows 事件查询。注入轮 B result.json 原本缺失，保持缺失并标注，不补造。两轮共3,600条原始逐帧记录保留。

历史3E两轮及其PASS/FAIL保留，打包时对原日志与已有3E审查包作字节校验。仅A失败的假设已不足以覆盖现象：现在B的Client角色也出现相同退出码和缺少result，但不能据此证明两次完全同根因。退出异常与认证等待、首包和补帧结果分别记录。

下一步的最小方向是捕获此 SteamTransport 释放窗口内的 native 退出/Shutdown 调用栈，或经独立授权设计测试专用、明确改变生命周期的实验来拆开最终 Client 释放与其他字段释放。当前标记不改变强引用和字段顺序，没有证据支持直接修正式 SteamTransport、调整 SDK 调用或忽略退出码。

本轮基线验收通过；本轮注入整体验收失败，停止进一步实验。正式初始化或释放策略均不在本轮修改。未提交、未推送、未执行破坏性 Git 操作。

## 已执行命令

```powershell
cargo test -p net-steam --features steam --example steam_lockstep
python -m unittest discover -s tools -p test_steam_lockstep_report.py
cargo build -p net-steam --features steam --example steam_lockstep
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode none -AuthMode auth-gate-only -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2f
# 上条整体PASS后才执行，唯一一次注入
powershell -NoProfile -ExecutionPolicy Bypass -File tools/steam-phase1.ps1 -Rounds 1 -LockstepFrames 600 -FaultMode drop-c-200-once -AuthMode auth-gate-only -TimeoutSeconds 150 -OutputRoot target/steam-lockstep-3a2f
```
