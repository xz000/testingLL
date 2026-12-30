# 统一帧 GUI 退出与 Steam 大厅异步操作复核

**最新进度**　新增[从房间列表回到原局](#从房间列表回到原局)复核，涵盖普通加入、启动直连与房主交接。已修复下文的大厅时序和入房失败处理。三机复现并修复[移交后无法取消准备](#等待房间)及[未满房确认被重复使用](#未满房确认被重复使用)。[三组关窗对照](#三组关窗对照)均未复现退出异常。此前 PC-A 的退出码 1 和 PC-C 的访问冲突仍未定位。各节行号对应当次构建输入。

## 三组关窗对照

2026-12-28，北京时间。上一轮[建房偏好复验](../../target/room-rules-v120-20261228/ROOM_RULES.md)两场对局完成后，C 的 PID 31040 在主菜单收到关窗请求排队记录，约 283 ms 后 Worker 读到退出码 `0xC0000005`。未取得同一进程的故障模块或调用栈。保留该轮整体失败。

本次基于 e7be090 加本地建房设置改动，三组均使用同一个独立 GUI 诊断构建，协议 119，AppID 908660。保留原有资源字段相对顺序、Steam 连接和退出策略。每组执行一次，均关闭音频。下表两项释放耗时以毫秒计，按 A、B、C 顺序列出。

| 场景 | Q 到关窗请求 | Context 字段释放 | Shutdown 调用耗时 | 退出码 |
| --- | --- | --- | --- | --- |
| [直接在主菜单关闭](../../target/gui-exit-v120-20261228/exit-test-v119-gui-exit-menu-20261228T011818-0a38895-1.json) | 不适用 | 229.5 / 217.0 / 38.3 | 25.3 / 25.5 / 33.4 | 0 / 0 / 0 |
| [连续两场，回菜单检查设置](../../target/gui-exit-v120-20261228/exit-test-v119-gui-exit-match-20261228T011909-6d9c90a-1.json) | 约 35 秒 | 261.6 / 221.4 / 35.7 | 33.7 / 25.8 / 25.2 | 0 / 0 / 0 |
| [连续两场，确认菜单和录像后关闭](../../target/gui-exit-v120-20261228/exit-test-v119-exit-quick-match-20261228T012521-7d88114-1.json) | 约 6 秒 | 258.1 / 223.0 / 37.2 | 34.7 / 25.4 / 30.2 | 0 / 0 / 0 |

两组对局均由 A、B 先后建房，每组 153 项检查通过。每端每组 2406 + 2286 帧，三个节点对的输入和 World 哈希逐帧一致，共复算 12 份录像、28,152 个 World 哈希。快速组省略第二场结束后的设置操作，仍等归队文件与录像检查完成。没有覆盖直接从结算页关闭或进程强退。

九次都观察到 [退出请求](../../client/src/main.rs#L14682)、[退出处理](../../client/src/main.rs#L14603)、事件循环返回及完整的 24 个标记。退出处理时对局已不活跃。[GameApp](../../client/src/main.rs#L14565) 释放 Context 前的 Client 强引用快照均为 1。随后依次观察到 Context 字段释放完成、Game 内 Steam 会话释放开始、Manager 进入、Shutdown 调用前与返回、Inner 尾部、Client 字段结束、Transport 尾部、会话字段结束及 Game 字段结束。未记录 unwind、访问冲突或 IPC 断言。计数是瞬时观测，字段结束也不保证所有共享资源已释放。

本次对照没有支持修改释放顺序或人为增加退出延时的证据。[此前 12 份连续两场的进程记录](../../target/gui-exit-v120-20261228/pre-probe-observations.json)中有 5 份出现 IPC 断言，均退出 0。PID 31040 未出现该断言。不能用断言判断根因。建议将独立探针用于后续常规换房复验，若复现，先按同一 PID 核对最后一个标记、异常线程与模块。详见[原始报告](../../target/gui-exit-v120-20261228/REPORT.md)和[观测方法及局限](../../target/gui-exit-v120-20261228/METHOD.md)。

2026-12-27 北京时间。分支 `codex/playtest-v107`，HEAD `12a8155fc8a1bf44e0e7bf61cc3bb41d3cdfd7e2`，含工作区改动。协议 10119。以[实测包构建清单](../../target/gui-unified-v10119/whole-match-chat-20261226/sources.sha256)定位版本，93 项一致。[全程聊天实测](STEAM_LOBBY_CHAT.md#全程聊天双机实测)的 66 项和其中原始运行目录的 51 项均复核通过，两份清单有重叠。未启动 Steam 对局，未更改游戏或测试包。

## C 的退出失败尚未定位

A、C 均完成两局，5574 帧已核对。两端在结算按 Q 返回主菜单后由 Worker 请求关窗。时间为各 Worker 记录的 UTC，最后两列只反映父进程观测。

| 节点 | PID | 菜单检查 | 关窗请求已排队 | 采集退出 | 退出码 |
|---|---:|---|---|---|---:|
| [A](../../target/gui-unified-v10119/whole-match-chat-live-20261226/test-v10119-whole-chat-ac-20261226T215820-b8b6b01-1/A/worker.jsonl) | 60232 | 22:01:34.813 | 22:01:37.175 | 22:01:37.544 | 0 |
| [C](../../target/gui-unified-v10119/whole-match-chat-live-20261226/test-v10119-whole-chat-ac-20261226T215820-b8b6b01-1/C/worker.jsonl) | 20252 | 22:01:35.079 | 22:01:37.566 | 22:01:37.754 | −1073741819（0xC0000005） |

两端都未记录强制停止、看门狗触发或 Rust panic。C 关窗请求与退出记录相隔约 188 ms，无法据此计算异常发生时刻。C 的[补查](../../target/gui-unified-v10119/menu-exit-review-20261227/exit-evidence/query.json)覆盖 UTC 22:01:20 至 22:08:10，检查最近 240 条 Application 记录中的相关事件以及匹配该运行目录的 WER 报告，未找到对应项。没有本次故障模块或栈。其他版本相同退出码的模块不应套用。

### 实际记录与源码路径

1. [录像收尾](../../client/src/steam/timeline/opening/gui/recording.rs#L217)在终局提交后取走录制对象并完成写入。[Q 返回](../../client/src/main.rs#L7968)调用 [reset_to_main_menu(false)](../../client/src/main.rs#L9276)，清理统一帧状态、归队记录和聊天。两端均记录了 finished、清除在线状态、回收传输、读取 Steam 语言。
2. [退房与移交](../../client/src/main.rs#L9319)取走房号，从 Host 或 Client 一个分支调用 LeaveLobby，再转移已有 Transport。[SteamSession::adopt](../../net-steam/src/session.rs#L685)沿用已有 Client 和回调，[清理当前房间范围](../../net-steam/src/transport_steam.rs#L209)。本地待发、待收队列清空不证明底层连接已经关闭。菜单持有会话时 [ensure_session](../../client/src/steam.rs#L1281)直接返回。未见该路径再次初始化或重复离场。
3. C 的[最后一行](../../target/gui-unified-v10119/whole-match-chat-live-20261226/test-v10119-whole-chat-ac-20261226T215820-b8b6b01-1/C/stderr.log)为 LobbyDataUpdate。该[回调先打印再筛选](../../net-steam/src/session.rs#L647)，队列上限 64。[没有归队提示时](../../client/src/main.rs#L9562)不会拿它判断回房。同一 UI 更新内可能两次串行驱动回调，公共入口见 [main.rs:7570](../../client/src/main.rs#L7570)，主菜单见 [steam.rs:1305](../../client/src/steam.rs#L1305)，等待入房见 [main.rs:10970](../../client/src/main.rs#L10970)。没有发现两个线程并发消费或同一回调执行两次的证据。
4. 以下属于源码推演。[CloseRequested](../../client/src/main.rs#L14725)设置退出请求，[new_events](../../client/src/main.rs#L14646)接受后调用[离场](../../client/src/main.rs#L5428)和[交接](../../client/src/steam.rs#L724)。此时 active 已清除，房号和 Host 已取走，二者均应直接返回。[run_app](../../client/src/main.rs#L14962)退出后，按 [GameApp 字段顺序](../../client/src/main.rs#L14608)先释放 ctx 字段，再释放 game 字段。共享对象的最终释放时间取决于剩余引用。[SteamSession](../../net-steam/src/session.rs#L490) 经 [SteamTransport](../../net-steam/src/transport_steam.rs#L37) 持有 Client。steamworks 0.13.1 的 src/lib.rs:88–105、566–572 中，最后一个强引用释放才可能经 Inner 的 Manager 进入 Shutdown。当前 GUI 没有这些执行边界，连 C 是否收到 CloseRequested 都无法直接证明。

[历史筛选](../../target/gui-unified-v10119/menu-exit-review-20261227/comparisons.json)以 run_id、节点、PID 去重，限定同一 PID 一次启动、一次退出、一次 close 排队、结算回菜单后成功接回会话且无 worker_error。14 份节点记录里，5 份以房间数据更新结束，含本次 C 和另外 4 份正常退出（C 三份、B 一份）。这 5 份均启用了聊天录制。仅凭最后一行或录制开关不能解释异常。不同构建和场景混合，不用来估计概率。

下一次若需要定位，仅在独立 GUI 诊断包记录关窗请求被处理、退出被接受、事件循环返回及原有应用对象释放完成，保留原字段顺序。对照直接从菜单关闭与完成对局回菜单后关闭。若再现，优先取本次进程对应的系统事件或原生栈。暂不改变连接关闭、SDK 调用或对象顺序。

## 另案：玩家可能看不到真实存在的房间

### 搜索随界面更新速度提前结束

[列表界面](../../client/src/main.rs#L10788)传入 120，发起当次就轮询。[tick_lobby_list](../../net-steam/src/session.rs#L1049)第 121 次直接报超时，跳过 done 检查。轮询来自 [GUI update](../../client/src/main.rs#L14818)，和 60 Hz 权威帧无关。下表控制的是每秒实际更新次数，显示器标称刷新率不能直接代入。模拟在 t=0 首次请求并轮询，在 t=1 s 当次轮询前派发成功回调。若此前已超时，用例在提前结束处报告失败。

| 更新次数/秒 | 本地截止约 | 当前收到 1 秒响应 | 隔离对照先看已完成结果 |
|---:|---:|---|---|
| 60 | 2.00 s | 成功 | 成功 |
| 120 | 1.00 s | 同次已成功，误报超时 | 成功 |
| 144 | 0.83 s | 已超时 | 已超时 |
| 240 | 0.50 s | 已超时 | 已超时 |

60 次/秒、3 秒才返回也提前超时。Valve 的 [RequestLobbyList 说明](https://partner.steamgames.com/doc/api/ISteamMatchmaking#RequestLobbyList)给出常见 0.3 至 5 秒，平台超时 20 秒，同时只能有一次搜索，发起新搜索会取消旧搜索。因此只调检查顺序不能解决高刷问题。当前采集的统一帧 GUI 历史日志没有找到这种超时记录，实机发生频率未知。

另有两个走向同一提示的分支。steamworks 0.13.1 的 src/matchmaking.rs:49–74 可回报 IOFailure。[列表回调](../../net-steam/src/session.rs#L1037)丢掉 Err，[读取结果](../../net-steam/src/session.rs#L1061)以空数组补缺，得到成功零间。真正本地超时时，[菜单也会清空列表](../../client/src/main.rs#L10821)。两者最终都可能显示[暂无可加入的房间](../../client/src/main.rs#L13847)。

### 建房、加入、取消与拒绝

* [建房与指定加入](../../client/src/main.rs#L10927)的 500、300×3 和自动寻找的 480 也是更新次数。[tick_lobby](../../net-steam/src/session.rs#L1093)先判超时，导致本次已送达的成功被重试覆盖或判为失败。模拟首次指定加入边界触发了第二次调用。UI 的[已等待秒数](../../client/src/main.rs#L13773)仅用于显示。
* [取消](../../client/src/main.rs#L7584)发生在驱动回调后、读取结果前。普通加入只清 GUI 的 pending，已提交的异步请求没有专门收尾。[新请求](../../net-steam/src/session.rs#L966)会替换旧槽位。旧房间 11 在取消同次成功，或在新请求后成功，均能进入新房间 22，但模拟接口未观察到退出 11。归队分支另有提前退房，本例没有覆盖。Valve 文档确认[创建成功时已在房内](https://partner.steamgames.com/doc/api/ISteamMatchmaking#CreateLobby)，[加入结果异步到达](https://partner.steamgames.com/doc/api/ISteamMatchmaking#JoinLobby)，[退出当前房间](https://partner.steamgames.com/doc/api/ISteamMatchmaking#LeaveLobby)在本地立即生效。这里仅证明游戏漏处理结果，实际成员残留及持续时间待实测。
* 仅静态发现。[入房落地](../../client/src/main.rs#L11044)先 take 会话、赋房号。[版本不符或归队找不到主机](../../client/src/main.rs#L11109)退房后提前返回，[错误分支](../../client/src/main.rs#L11190)没有交回会话或撤销房号。若本次会话由菜单自动建立，tried 仍为 true，[下次自动初始化](../../client/src/steam.rs#L1281)会短路，重新点搜索可能一直显示搜索中。退回顶层再选 [Steam](../../client/src/main.rs#L7877)可走显式初始化。与 C 正常交回会话的执行路径不同。

### 离线复现与建议顺序

[提取脚本](../../target/gui-unified-v10119/menu-exit-review-20261227/offline.py)直接编译当前会话方法和 GUI 取消分支，Steam 回调及外围 UI 为替身。每个用例断言期望行为。[原逻辑](../../target/gui-unified-v10119/menu-exit-review-20261227/original.log) 5 过、10 失败。[隔离对照](../../target/gui-unified-v10119/menu-exit-review-20261227/contrast.log)只在两个超时判断中优先处理 done，9 过、6 失败。对照解决建房一次、指定加入两次和列表一次临界冲突。余下为提前截止三次、搜索失败伪装成空一次、取消两次。没有改动产品代码。不能据此认定发生过实机残留或 C 的异常已解决。

1. 优先改列表。用单调时间对齐平台超时，先读取已完成结果，传递真实错误，区分查无房间与查询失败。保留版本筛选。搜索中防重复刷新，缺少会话也要结束搜索并可返回重试。测试覆盖上述四档刷新、3 秒响应、空表、IOFailure 及真正无应答。
2. 建房与加入也按时间管理独立期限，优先消费结果。取消或超时后保留待收尾请求，成功时只离开已放弃且未被新操作使用的房间。尤其要保护取消后立即重进同一房间的情况。不要直接套用搜房的取消语义。
3. 版本和归队检查通过后再交出会话并提交当前房号。失败应仍能从菜单立刻搜索或加入。验证连续两次入房、旧版邀请、归队目标变化和正常退房。

## 2026-12-27 跟进 · 大厅修复与 A/C 验证

上文是改动前的调查，原始文件和失败记录保留。修复范围限于大厅请求、会话移交、搜索提示及回归测试。[相对上一版实测包的 7 个文件差异](../../target/gui-unified-v10119/lobby-deadlines-20261227/lobby-only.patch)以及[本次构建输入](../../target/gui-unified-v10119/lobby-deadlines-20261227/sources.sha256)将这些改动与工作区已有的统一帧、聊天改动分开。没有调整锁步、身份协议、关闭 P2P 的方式或析构顺序。

### 本次调整

* [时间预算](../../client/src/main.rs#L285)和[请求状态](../../net-steam/src/session/pending.rs#L10)改用 Instant。保留 start_* 的数值参数，每单位 1/60 秒，按实际经过时间判断。GUI 列表搜索 20 秒，建房 25 秒，自动搜索加加入共享 25 秒，指定房号单次 5 秒、最多 3 次。已收到的成功或拒绝先处理，只有无应答允许按原规则重试。旧版高频轮询探针若依赖调用次数超时，实际等待时长也会改变，外层看门狗保持原样。
* [搜索回调](../../net-steam/src/session.rs#L959)保留错误。[列表](../../client/src/main.rs#L10763)区分搜索中、Steam 不可用、失败、超时、成功空列表。按 R 不会覆盖进行中的搜索。切回列表时只复用仍在进行的请求。新搜索清空旧筛选数据，继续按协议版本过滤。
* [取消](../../client/src/main.rs#L7593)使本次请求失效。已完成的成功结果和以后到达的成功回调都由[请求记录](../../net-steam/src/session/pending.rs#L119)跟踪。回调只记结果，等 [Steam 回调分发结束](../../net-steam/src/transport_steam.rs#L285)再处理退房。新请求正进入同一房间时暂缓退出，成功保留，失败或取消再释放。不同房间独立处理。
* [进房检查](../../client/src/main.rs#L11055)先借用菜单会话，成功后移交 Transport 和写入房号。若版本或归队检查未通过，走[退房回滚](../../net-steam/src/session.rs#L688)，保留菜单会话。此拒绝路径通过源码核对和编译，尚未实测旧版邀请或归队失败。

### 验证

* [离线工作区](../../target/gui-unified-v10119/lobby-deadlines-20261227/unified-final.log) 1,015 通过，39 忽略。[Demo 客户端](../../target/gui-unified-v10119/lobby-deadlines-20261227/demo-final.log) 346 通过，3 忽略。默认客户端检查与统一帧 release GUI 构建通过。新增 [13 个异步状态测试](../../net-steam/src/session/pending/tests.rs)和 2 个客户端测试。30、60、120、144、240、1000 次更新/秒、最长 20 秒的列表响应、无应答、拒绝和回调交错均为离线模拟，不能视为真实显示器或网络延迟测量。
* A 房主、C 客户端，AppID 908660，协议 10119。两端实测 EXE `9EB5A51F854CC958C5FEEFE388F85488C610814C8DD4C644562C1FE84096B23D`，DLL `EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75`。B 首次预检时锁屏，未参加。
* [大厅 20/20](../../target/gui-unified-v10119/lobby-deadlines-20261227/test-v10119-lobby-cancel-ac-20261226T223116-bc11445-1/report.json)。[C 日志](../../target/gui-unified-v10119/lobby-deadlines-20261227/test-v10119-lobby-cancel-ac-20261226T223116-bc11445-1/C/stderr.log)记录首次搜索、主动刷新、取消后重搜分别用时 333.6、230.5、350.2 ms，都是 UI 侧经过时间。三次均只显示目标房间。第一次按 Enter 后快速按 Q，依次记录取消、LobbyEnter 成功、退出已取消房间。第二次加入同一房号成功。[A 日志](../../target/gui-unified-v10119/lobby-deadlines-20261227/test-v10119-lobby-cancel-ac-20261226T223116-bc11445-1/A/stderr.log)依次观察到有一人加入、准备、取消准备、离场。两端回到主菜单，进程退出码均为 0。本轮确认补偿退房调用，未量测服务端成员列表清除的精确时间。两个未完成请求同时指向同一房间的情况仅在离线回归中覆盖。
* [同脚本完整对局 64/64](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/test-v10119-whole-chat-ac-20261227T015247-acbdb43-1/report.json)及[进程分项复核](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/review.json)。使用本次大厅测试的同一 EXE 和 DLL，控制器、节点脚本、报告器、进程复核脚本与上次 C 异常退出时逐字节一致。A 建房，C 按房号加入。两小局共 5,574 帧，0–5573 连续且两端一致。各收到 10 条消息，包含商店截止、战斗、暂停及结算。两端 .cbr 相同且分别复算通过。C 的独立聊天轨与录像匹配 7 条。房间输入的 1 条和终局后的 2 条不在对局聊天轨内。只用了发送到游戏窗口的按键和点击，实体 Shift+Enter 和中文输入法选字尚未验收。
* 本轮完整对局 [A](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/test-v10119-whole-chat-ac-20261227T015247-acbdb43-1/A/worker.jsonl) PID 72976，[C](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/test-v10119-whole-chat-ac-20261227T015247-acbdb43-1/C/worker.jsonl) PID 31404。两端在结算按 Q 返回菜单，检查点数量均为 0，正常关窗，退出码均为 0，无看门狗或强制终止。[A stderr](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/test-v10119-whole-chat-ac-20261227T015247-acbdb43-1/A/stderr.log) 与 [C stderr](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/test-v10119-whole-chat-ac-20261227T015247-acbdb43-1/C/stderr.log) 末尾都出现下列两行，缺少原生线程和精确发生时间。上次 C 退出码 0xC0000005 时没有这两条输出。无法据此将历史故障归因于 IPC、PC-C 或大厅代码。两次使用不同构建和随机种子，暂记未复现，不宣称修复。

```text
src\common\ipcclient.cpp (102) : !"Invalid pipe handle specified"
src\common\interfacemap.cpp (966) : Assertion Failed: IPC call to IClientNetworkingUtilsSerialized::PostConnectionStateMsg failed to read result code.
```

[验证汇总](../../target/gui-unified-v10119/lobby-deadlines-20261227/verification.json) · [大厅证据清单](../../target/gui-unified-v10119/lobby-deadlines-20261227/SHA256SUMS) · [完整对局证据清单](../../target/gui-unified-v10119/lobby-deadlines-full-ac-20261227/SHA256SUMS)。上述 target 路径为本地证据，不随 Git 分发。

## 等待房间

2026-12-27，统一帧 10119，AppID 908660。以下均为开局前的房间行为。已开局的对局迁移另有权威和恢复规则。

### 从玩家操作复现

三人都准备好，倒计时进入最后两秒后 A 按 Q 退出。C 接管，B 仍留在房间。人数不足，新房主没有确认开局，B 此时应能按 U 取消准备。

| 三机 GUI 实验 | 结果及可核查证据 |
| --- | --- |
| [普通退房](../../target/gui-unified-v10119/room-clock-20261227/test-v10119-clock-abc-20261227T021008-3d19ced-1/review.json) | A 离房，B 和 C 观察到的静默时间分别为 4.016、4.001 秒。移交前后 B 的准备和取消都能送达。B 有 81 ms Steam 锁等待及退出 IPC 警告。 |
| [仅暂停房间心跳](../../target/gui-unified-v10119/room-silence-20261227/test-v10119-silence-abc-20261227T021447-7d6e253-1/review.json) | [隔离副本](../../target/gui-unified-v10119/room-silence-20261227/silence.patch)暂停 A 的 RosterReady 广播 5502 ms。B/C 静默 4.001/4.000 秒后进入等待，各自再等 1.532 秒后恢复。两人都能准备和取消。未模拟断网。 |
| [锁定时退房，修复前](../../target/gui-unified-v10119/room-countdown-20261227/test-v10119-countdown-abc-20261227T021307-15a97ae-1/review.json) | **失败**。A 最后一次采样剩 1.83 秒。C 已无倒计时，B 仍记录 `ignoring ready-cancel during locked countdown`。 |
| [同场景修复后](../../target/gui-unified-v10119/room-countdown-fixed-20261227/test-v10119-countdown-abc-20261227T021742-1c58e32-1/review.json) | **通过**。A 最后一次采样剩 1.80 秒，B 取消准备，C 收到并显示已准备的客人由 1 变 0。两轮控制器与节点脚本逐字节相同。 |
| [四人房未满](../../target/gui-unified-v10119/room-vacant-fixed-20261227/test-v10119-vacant-abc-20261227T021853-edcba54-1/review.json) | 三端 Steam 好友状态均为 3/4，移交后 B/C 均为 2/4。两人都准备后等过完整 5 秒仍未自动开局，C 仍按 3 个客人槽处理，能收到 B 取消准备。 |

五轮的十五个进程退出码均为 0，失败轮有完整日志。[分项判定与哈希](../../target/gui-unified-v10119/room-clock-fixed-20261227/review.json)。前两种二进制分别用于早期房间计时验证和定向模拟。最后两轮使用相同正式代码构建，未加入模拟。

### 原因与边界

* [原逻辑离线复现](../../target/gui-unified-v10119/room-clock-20261227/before.txt)按每秒 240 次更新推演，初次等房主从 30 秒缩到 7.5 秒，心跳超时从 4 秒缩到 1 秒，等移交从 120 秒缩到 30 秒。[房间时钟](../../client/src/steam/room_time.rs)改用 ggez 单调时间，成员表检查每 500 ms 采样一次，连续四次缺席才退房。卡顿恢复不会补做多次检查。[主菜单归队探测](../../client/src/main.rs#L9498)也按秒计时，3 秒无回复保留提示，10 秒后才重查。
* [等待期间](../../client/src/main.rs#L9710)先核验 Steam owner 和本端成员身份。仍是同一房主时，[统一分派](../../net/src/lockstep.rs#L2234)保留房主发来的名单、开局指令和首帧，正常流程随后消费。[来源与一次消费回归](../../net/src/lockstep/dispatch_tests.rs#L50)覆盖伪造和旧房主消息。
* 旧逻辑让本地最后两秒的按键锁挡住了房主撤销倒计时，归零后仍满足锁定条件。现在[统一帧客户端](../../client/src/steam/room_edit.rs#L20)收到最新的非全员准备状态后解除倒计时。没有新包时沿用上次状态。房主真正更换时[清理准备界面](../../client/src/main.rs#L10456)，保留本人的准备意愿。仍在有效倒计时最后两秒时禁止取消，界面提示同步。
* 入房时创建的预览 World 人数会因到达顺序不同而变化。原先有人把三人房显示成 2/2，接管也使用当时的名单长度创建 Host。现在[好友状态](../../client/src/steam.rs#L907)和[接管](../../client/src/main.rs#L9756)复用房间人数上限。客户端[从大厅同步人数上限](../../client/src/steam.rs#L813)，新房间先重置回退值。

[本轮代码差异](../../target/gui-unified-v10119/room-clock-fixed-20261227/room-changes.patch)以此前大厅验证快照为基准。[统一帧工作区](../../target/gui-unified-v10119/room-clock-fixed-20261227/unified-final.log) 1024 通过、39 忽略，[Demo 客户端](../../target/gui-unified-v10119/room-clock-fixed-20261227/demo-final.log) 354 通过、3 忽略。默认和 steam 单独构建检查通过。更新频率由单元测试模拟，未切换实机显示器刷新率，未实测真实断网或超时 120 秒。

### 最终构建三机完整对局

[实测报告](../../target/gui-unified-v10119/room-game-chat-abc-20261227/test-v10119-whole-chat-abc-20261227T022014-f782901-1/report.json) 98 项全部通过。与锁定退房修复后、四人房未满两轮使用相同 EXE，SHA-256 为 `0E5E9CC88337ABC0CF87272837D8713C5DE709EEE5F9656EA936CD934E974FD2`。[构建输入核验](../../target/gui-unified-v10119/room-clock-fixed-20261227/verification.json)覆盖 97 个清单文件。

* A 建房，B/C 加入。正常从全员准备进入统一帧 FFA。两小局共 5764 帧，0–5763 逐帧输入和 World 哈希三对比较均无差异。B、C 各自的实时哈希核对通过 196/196。C 在第 997 帧买鞋，录像中没有其他非空操作。
* B 在房间发言，C 从房间带着草稿进入商店，A 和 C 分别覆盖商店截止、战斗、暂停、下一轮商店和结算。三端各收到 10 条。三份录像逐字节相同，均通过离线复算。A 只录游戏，B/C 的独立聊天轨各保存 7 条对局内消息，正文、发送人和接收帧匹配。房间 1 条、终局后 2 条未写入聊天轨。
* 三端返回菜单并退出，退出码全为 0。没有复现历史退出问题。这场对局用短时商店、静音及窗口消息驱动，未覆盖实体按键、中文 IME 选词、音频或战斗中迁移。[对局原始文件清单](../../target/gui-unified-v10119/room-game-chat-abc-20261227/test-v10119-whole-chat-abc-20261227T022014-f782901-1/SHA256SUMS) 64 项复核通过，[本轮本地清单](../../target/gui-unified-v10119/room-clock-fixed-20261227/SHA256SUMS) 297 项复核通过，路径相对 `target/gui-unified-v10119/`，排除隔离副本工作树和编译缓存。

## 未满房确认被重复使用

2026-12-27。四人房里 A、B、C 都准备，A 按回车，B 在倒计时中按 Q 离房。此时 A、C 都准备好了，[第 0 帧前的成员与准备检查](../../net/src/lockstep.rs#L1632)自然能通过。但 A 只确认过三人开局。原 GUI 每次更新都把倒计时状态作为确认信号。原有离线用例只在首个更新传入确认，漏掉了 GUI 和开局逻辑之间的差别。

* [修复前原始日志](../../target/gui-unified-v10119/room-confirm-before-20261227/test-v10119-confirm-abc-20261227T023052-d56832c-1/A/stderr.log#L78)中，A 只确认一次。成员从 3 变 2，倒计时又从 4.78 秒向下走，随后 A/C 进入两人局。[该轮失败](../../target/gui-unified-v10119/room-confirm-before-20261227/test-v10119-confirm-abc-20261227T023052-d56832c-1/review.json)，两端仍同步完成 2367 帧，三端退出码均为 0。
* 现在[开局记录](../../client/src/steam/timeline/opening.rs#L87)保存等待确认或正在倒计时的那份名单和设置。[房主回车或点击](../../client/src/main.rs#L10046)只在当次更新生效，[核对开局记录](../../client/src/steam/timeline/opening/gui.rs#L32)后才能启动未满房倒计时。名单、规则或准备状态变化导致倒计时撤销时，房间内[显示提示](../../client/src/main.rs#L4971)，不踢人。满员且全员准备仍能自动开启倒计时。[发帧前核验](../../net/src/lockstep.rs#L1654)不变。检测依据是客户端已经观察到的数据，无法预知尚未送达的离房通知。
* [原脚本复测](../../target/gui-unified-v10119/room-confirm-fixed-20261227/test-v10119-confirm-abc-20261227T071427-e447cb7-1/review.json)开局行为通过，整体失败。[A 的第 82–96 行](../../target/gui-unified-v10119/room-confirm-fixed-20261227/test-v10119-confirm-abc-20261227T071427-e447cb7-1/A/stderr.log#L82)显示原确认失效，倒计时清零，A 第二次按回车才重新倒计时。A/C 逐帧一致，2367 帧，两份录像相同且复算通过。B 在开局前返回主菜单，无游戏帧。
* [A 的 Worker](../../target/gui-unified-v10119/room-confirm-fixed-20261227/test-v10119-confirm-abc-20261227T071427-e447cb7-1/A/worker.jsonl)记录 PID 78504 在返回菜单后收到关闭窗口命令，07:16:46.1268433 UTC 退出码 1。没有触发看门狗。B/C 退出码均为 0，有 IPC 警告。按[校正后的 UTC 窗口](../../target/gui-unified-v10119/room-confirm-fixed-20261227/test-v10119-confirm-abc-20261227T071427-e447cb7-1/A/application-window-UTC.json)查 Windows Application 1000、1001、1002、1026，未发现匹配记录。首次查询文件 `application-window.json` 时间转换偏移 8 小时，作废。缺少终止栈，不能判定具体原因。
* [旧房主补位](../../target/gui-unified-v10119/room-owner-refill-20261227/test-v10119-refill-abc-20261227T071724-c352afe-1/review.json)通过 37/37 项。A 离房，C 接管，A 从列表重新加入同一房间。A 未准备时房间满员仍未开局，按 U 后才自动倒计时。第 0 帧的槽位为 C、A、B。三端 0–2461 帧一致，A/B 在线校验各 83/83，三份录像字节相同且复算通过，三个进程退出码均为 0。

[本次代码差异](../../target/gui-unified-v10119/room-confirm-fixed-20261227/changes.patch)及[构建与验证汇总](../../target/gui-unified-v10119/room-confirm-fixed-20261227/verification.json)保存在本机测试目录。开局专项 9 项通过，统一帧工作区 1026 项通过、39 项忽略，Demo 356 项通过、3 项忽略。97 份构建输入与快照及工作区相符，修复前后使用相同倒计时退出脚本，修复后两轮使用相同程序。[校验清单](../../target/gui-unified-v10119/room-confirm-fixed-20261227/SHA256SUMS)覆盖 167 份文件，基准目录为 `target/gui-unified-v10119/`。实机确认用回车，鼠标共用确认入口，未单测鼠标操作和提示文字的视觉效果。

## 从房间列表回到原局

2026-12-28，开发分支，AppID 908660，协议 119。三机使用独立测试目录，关闭音频，开局后购买技能和物品，由 C 暂停。以下时间与帧号均取自各端自身日志。测试脚本只在列表唯一房号与本轮房号一致时按回车。

* [修复前的 B](../../target/room-return-v120-20261228/test-v119-return-list-20261228T055412-e40cd49-1/B/stderr.log#L1633)在 next=1433、槽位 2 主动离开，探活确认房间仍在。从列表加入同一房间，LobbyEnter 成功，状态显示“3/3 等待中”。18 秒观测期内没有走归队握手。[该轮失败](../../target/room-return-v120-20261228/test-v119-return-list-20261228T055412-e40cd49-1/review.json)。关窗收尾时 A 退出码 1，B/C 为 0。A 的 Worker 写日志和 C 的控制端读日志还分别出现了文件占用错误。没有证据把这些退出或采集异常归因于归队。
* 原先只有主菜单 Y 填入显式归队目标。[统一入房入口](../../client/src/main.rs#L10985)现在也为普通 Join 检查实际房号、SteamID、记录有效期、协议和对局标识。启动直连时先按账号读取[本地归队记录](../../client/src/steam/timeline/opening/gui/returning/checkpoint.rs#L115)。[命中记录](../../client/src/steam/timeline/opening/gui/returning.rs#L732)仅选择握手，仍由原有流程验证当前房主、名单、开局数据与快照。创建新房不查归队目标。未实际点击好友邀请，代码路径与列表汇合。
* [首次修复复验](../../target/room-return-v120-fixed-20261228/test-v119-return-list-20261228T055830-68f53fc-1/review.json)已收到与房主一致的快照，控制脚本却要求本机离开进度 1453 等于房主暂停进度 1460，提前收尾。保留整轮失败。暂停前已由房主执行、尚未在客户端消费的帧可以由归队快照覆盖。
* [完整复验](../../target/room-return-v120-fixed-20261228/test-v119-return-list-complete-20261228T060114-15b22ff-1/review.json)改为比较[房主发送的快照](../../target/room-return-v120-fixed-20261228/test-v119-return-list-complete-20261228T060114-15b22ff-1/A/stderr.log#L1906)与[归队端安装的快照](../../target/room-return-v120-fixed-20261228/test-v119-return-list-complete-20261228T060114-15b22ff-1/B/stderr.log#L1710)。B 仍在槽位 2，快照覆盖 1478–1483。随后 1484–2405 共 922 帧输入与 World 哈希三端逐帧相同，结算相同，三端返回菜单、移除归队记录并退出 0。B 再开建房界面核对了冰面默认值。
* [首次交接复验](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-complete-20261228T060414-1444264-1/review.json)中，B 重启后以 `+connect_lobby` 重新加入。C 接任、B 跟随、A 从列表归队时三者均为 next=1447，快照哈希 `03b5ce4f0780ade9`。控制脚本错误要求 C 另有一条生成快照的日志，于暂停期提前收尾。C 关窗后 B 短暂再次接任。保留整轮失败。接管时[已交入基线](../../client/src/steam/timeline/opening/recovery/loss.rs#L311)，[房主回复](../../net/src/lockstep.rs#L1611)可复用同一进度的缓存。只有实际重建时才会调用[生成快照的闭包](../../client/src/steam/timeline/opening/gui/returning.rs#L695)。
* [交接完整复验](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/review.json)使用同一修复构建。[B 重启直连](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/B/stderr2.log#L14)从本地 next=1418 恢复到房主 next=1424，槽位 2。A 主动离开。[C 接任](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/C/stderr.log#L1893)前消化 1421–1423 三个待执行帧，继承暂停和剩余次数。[B 跟随](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/B/stderr2.log#L70)、[A 从列表以槽位 0 归队](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/A/stderr.log#L1946)与 C 的基线均为 next=1424，哈希 `b04fe53485597d31`。解除暂停后三端 1424–2405 共 982 帧输入和 World 哈希逐帧相同，比分和名次一致。C 再建房时冰面选项从默认值起步。三个账号、四个游戏进程均正常退出。

[列表归队录像](../../target/room-return-v120-fixed-20261228/test-v119-return-list-complete-20261228T060114-15b22ff-1/recordings.json)及[交接录像](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1/recordings.json)中，完整对局、归队后完成的片段、已生成的聊天文件均通过离线校验。主动离开的未完结前段没有终局记录，校验器退出 1，符合[原有行为](STEAM_PHASE_PLAN.md)。[第一场](../../target/room-return-v120-fixed-20261228/test-v119-return-list-complete-20261228T060114-15b22ff-1-coverage.json)和[第二场](../../target/room-return-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T060729-98493e9-1-coverage.json)逐条对回日志，各场 A、B、C 的实际执行和录像输入数分别为 2406、2400、2406，内容与顺序一致。

[本地校验汇总](../../target/room-return-v120-fixed-20261228/verification.json)、[代码差异](../../target/room-return-v120-fixed-20261228/worktree.patch)和[文件清单](../../target/room-return-v120-fixed-20261228/SHA256SUMS)保留了复现、两轮控制脚本误判和两轮完整验收的记录。文件清单以 `rust_remake` 为基准。实测使用本地正式版功能组合，未上传。记录缺失、被删除或超过归队时限时不会自动恢复，本轮未实测这些情况下的房间提示。

## 进行中的空位保留给原参赛者

2026-12-28，协议 v119，本地正式版功能组合。两人房开局后 B 暂离。[C 从搜索结果进入](../../target/room-admission-v120-20261228/test-v119-outsider-20261228T062834-cf722d3-1/C/stderr.log#L26)占了最后一个 Steam 席位，尽管 C 没有游戏槽位，也没有消费对局帧。B 按 Y 时 [Steam 返回 Full](../../target/room-admission-v120-20261228/test-v119-outsider-20261228T062834-cf722d3-1/B/stderr.log#L1579)，C 退房后才归队成功。之前只筛选协议版本，还会让非参赛者在等待室持续等待。

* [房主发布固定名单](../../client/src/steam/timeline/opening/gui.rs#L379)后，[房间列表](../../client/src/main.rs#L10771)只为持有效归队记录的原参赛者显示这间房。[自动匹配](../../net-steam/src/session.rs#L1033)跳过已开局房间。好友状态进入商店和战斗后清除加入链接。[Steam 全局锁房](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SetLobbyJoinable)连受邀用户也会挡住，因此开局时不强制锁房。
* 旧列表、邀请、指定房号和 Y 通过 [RequestLobbyData](../../client/src/main.rs#L848) 取得房间状态，最多等待 5 秒。[检查通过才申请入房](../../client/src/main.rs#L10919)，[实际进房后再检查](../../client/src/main.rs#L11035)。如果名单更晚到达，等待室会[让未参赛者离房](../../client/src/main.rs#L7602)，保留名单中尚未收到第 0 帧的玩家。
* [归队条件](../../client/src/steam.rs#L251)核对当前账号、房号、固定槽位顺序、参与资格、协议和有效期。换房主不会改变这些条件。最终恢复仍由原有握手校验当前房主和快照。房间元数据只用于筛选和拒绝入房。
* [离线回归](../../client/src/steam.rs#L1864)覆盖等待房、局外人、删除或过期记录、错误房号或账号、已结束记录、损坏名单、槽位重排与房主变更。

三机实测使用原 AppID 908660，独立配置目录和静音窗口，操作自动发给测试进程。首版[两人房复测](../../target/room-admission-v120-fixed-20261228/test-v119-admission-20261228T064724-0a81640-1/review.json)通过。[首次交接](../../target/room-admission-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T105202-330dd87-1/review.json)恢复后 987 帧一致、四个游戏进程退出码均为 0。该轮[控制器](../../target/room-admission-v120-fixed-20261228/test-v119-return-handoff-cache-20261228T105202-330dd87-1/controller.jsonl)收尾时打开 C 正在写入的 worker.jsonl 遇到文件占用，整体判定仍为失败。后续测试脚本为写入端显式指定读写共享。游戏端还收紧了邀请到达当帧的菜单输入，并让进房核验与握手共用同一份归队记录。

最终构建 [两人房复测](../../target/room-admission-v120-final-20261228/test-v119-stale-entry-20261228T105723-e8367a9-1/review.json)中，C 在开局前先搜到房间，等 A、B 进入战斗且 B 离开后才点击。[旧列表被拒，重新搜索隐藏](../../target/room-admission-v120-final-20261228/test-v119-stale-entry-20261228T105723-e8367a9-1/C/stderr.log#L22)，[重启后按同一房号直连](../../target/room-admission-v120-final-20261228/test-v119-stale-entry-20261228T105723-e8367a9-1/C/stderr2.log#L13)也在 JoinLobby 前被拒。B 第一次按 Y 即恢复原槽位。快照覆盖 1422、1423 两帧，随后 1424–2386 共 963 帧的输入、World 哈希及最终比分一致。[逐条核对录像](../../target/room-admission-v120-final-20261228/test-v119-stale-entry-20261228T105723-e8367a9-1-coverage.json)确认 A、B 的 2387 和 2385 条已执行输入均有记录。

最终构建[三机交接复测](../../target/room-admission-v120-final-20261228/test-v119-return-handoff-cache-20261228T110038-bba52ff-1/review.json)中，B 重启后按房号归队，恢复至 next=1435。A 主动离开后 C 接管，B 跟随，A 从列表回到原槽位 0。三端恢复到同一基线，1435–2405 共 971 帧输入、World 哈希和结算一致，游戏进程全部正常退出，日志完整收回。[录像输入检查](../../target/room-admission-v120-final-20261228/test-v119-return-handoff-cache-20261228T110038-bba52ff-1-coverage.json)确认三端分别有 2406、2400、2406 条实际输入和等量录像记录。

[两人局录像校验](../../target/room-admission-v120-final-20261228/test-v119-stale-entry-20261228T105723-e8367a9-1/recordings.json)和[三人局录像校验](../../target/room-admission-v120-final-20261228/test-v119-return-handoff-cache-20261228T110038-bba52ff-1/recordings.json)中，5 段带终局的录像和 2 份聊天文件通过。主动离开时的 3 段前半场没有终局标记，不能单独通过完整录像校验。上述帧数按各端实际输入计算，不把快照覆盖的帧算成客户端执行过的帧。

范围与限制。准入检查由更新后的客户端执行，无法强制旧客户端遵守。未改变手动锁房、锁步和恢复协议。未实测好友覆盖层点击邀请、网络延迟导致名单晚于入房回调的瞬间或名单发布失败。无名单仍按等待室处理。可查[本地结果](../../target/room-admission-v120-final-20261228/verification.json)、[工作区差异](../../target/room-admission-v120-final-20261228/worktree.patch)及[完整性清单](../../target/room-admission-v120-final-20261228/SHA256SUMS)，清单路径相对 rust_remake。

## 锁定等待室与对局归队

2026-12-28，AppID 908660，正式版功能组合，协议 v119。修正了另一种无法归队的情况。修复前 A 在 B 入房后[按 L 锁房](../../target/room-lock-before-20261228/test-v119-lock-restore-20261228T110539-dccaaad-1/A/stderr.log#L78)，两端完成开局。B 在战斗暂停时离开，按 Y 通过本地检查后收到 [LobbyEnter NotAllowed](../../target/room-lock-before-20261228/test-v119-lock-restore-20261228T110539-dccaaad-1/B/stderr.log#L1507)。除了 A 没有其他成员，占位问题里的 Full 在此轮没有出现。两台游戏进程退出码均为 0。

[SetLobbyJoinable](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SetLobbyJoinable) 关闭时所有人都无法进入，包括好友和受邀者。现在 [L 键](../../client/src/main.rs#L9883)仅在 Steam 接受变更后才改等待室的锁状态。房主应用开局帧或接管对局时，[先发布固定参赛名单，再启用归队](../../client/src/steam.rs#L275)。名单不合法或写入返回失败时不发出解锁请求。[离线回归](../../client/src/steam.rs#L1839)检查这两个操作的顺序与错误返回。[SetLobbyData](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SetLobbyData) 可能延迟批量发送。操作返回成功不能保证所有客户端都已看见名单，仍保留入房前后和等待室检查。

[三机复测](../../target/room-lock-fixed-20261228/test-v119-locked-admission-20261228T111005-24dc64f-1/review.json)用相同的两人房流程，另外让 C 在开局前缓存房间列表。A 按 L 锁房后开局。B 离开，C 点击旧列表、刷新和重启直连都没有占位。B 第一次按 Y 即[回到 1 号槽位](../../target/room-lock-fixed-20261228/test-v119-locked-admission-20261228T111005-24dc64f-1/B/stderr.log#L1623)。快照覆盖 1443，1444–2386 共 943 帧输入和 World 哈希逐帧相同，比分一致。四个进程正常退出。[录像检查](../../target/room-lock-fixed-20261228/test-v119-locked-admission-20261228T111005-24dc64f-1/recordings.json)中，A 的整局和 B 的归队段通过，B 离开前未结算的半场缺终局标记。

[倒计时中途入房](../../target/room-lock-fixed-20261228/test-v119-late-arrival-20261228T111325-0076b96-1/review.json)单独验证三人房。A、B 两人就绪，A 按回车确认未满房开局。C 随后入房，[房主撤销原倒计时](../../target/room-lock-fixed-20261228/test-v119-late-arrival-20261228T111325-0076b96-1/A/stderr.log#L88)。C 保持未准备超过 6 秒，三人都没有开局帧。C 按 U 后重新倒计时，三端各开局一次，0–2405 共 2406 帧的输入、World 哈希和最终结算一致，三份完整录像通过。[新增离线测试](../../client/src/steam/timeline/opening/gui/tests.rs#L34)还把名单变化压到最后 0.25 秒，模拟 Steam 成员变化早于槽位刷新和 C 的准备包。该路径没有修改倒计时或锁步逻辑。

本地录像输入核对脚本最初从目录名推断人数，把此场误当成两人局。改用开局名单与三端账号核对后，[三端已执行的 2406 帧](../../target/room-lock-fixed-20261228/test-v119-late-arrival-20261228T111325-0076b96-1-coverage.json)均与各自录像逐条对应。此处未模拟名单恰好在已发出第 0 帧后才到达的网络延迟。

### 锁定的等待室更换房主

另一条路径发生在开局前。A 锁房退出，B 在[接管等待室](../../target/room-lock-fixed-20261228/test-v119-waiting-lock-transfer-20261228T111634-09ceb12-1/B/stderr.log#L23)后，C 仍然搜不到房间，按房号[直连收到 NotAllowed](../../target/room-lock-fixed-20261228/test-v119-waiting-lock-transfer-20261228T111634-09ceb12-1/C/stderr2.log#L14)。以上是直接证据。旧版 B 的锁图标和第一次 L 键依据本机初始化的 false 判断，未读取原房主的选择，因此会显示开放并再次上锁。这一项来自代码核对，未用截图取证。

[WaitingLock](../../client/src/steam.rs#L189) 仅保存本房间等待期的选择。原房主按 L 且 Steam 接受后才同步房间字段 `cb_waiting_locked`。接任者沿用该选择，不主动开门。接任者自己成功操作后，延迟到达的旧值不覆盖新选择。[回归测试](../../client/src/steam.rs#L1817)覆盖旧值、失败回执与连续交接。显示用的字段不参与房间授权、开局、玩家设置、快照或帧同步。旧房主未支持此字段、写入不成功或移交早于元数据传播时，接任者可能暂时不知道真实锁状态。

[最终构建实测](../../target/room-lock-final-20261228/test-v119-waiting-lock-transfer-20261228T112025-9994ea9-1/review.json)中，[B 接管时记录 true](../../target/room-lock-final-20261228/test-v119-waiting-lock-transfer-20261228T112025-9994ea9-1/B/stderr.log#L23)，C 仍被拒绝，B 按一次 L 后 C 从列表进入同一房间。[C 同一进程的两次回执](../../target/room-lock-final-20261228/test-v119-waiting-lock-transfer-20261228T112025-9994ea9-1/C/stderr2.log#L13)依次为 NotAllowed、Success。三台机器未进入对局，四个进程退出码均为 0。

最后用同一份包含两处修复的构建[复测锁房开局](../../target/room-lock-final-20261228/test-v119-locked-admission-20261228T112250-ea23b6c-1/review.json)。C 的旧列表点击与重启直连均在 JoinLobby 之前被拒，刷新后看不到这间房。B 一次 Y 回到原槽位，快照覆盖 1361–1364，随后 1365–2386 共 1022 帧输入与 World 哈希完全相同，最终比分一致。四个进程正常退出。[录像对账](../../target/room-lock-final-20261228/test-v119-locked-admission-20261228T112250-ea23b6c-1-coverage.json)中 A、B 的 2387 与 2383 个实际执行帧都与各自录像一致。B 离开前的未完结前段仍不能作为独立完整录像校验。

[本地汇总](../../target/room-lock-final-20261228/verification.json)、[相对 HEAD 的全部在改源码与文档差异](../../target/room-lock-final-20261228/worktree.patch)、[文件清单](../../target/room-lock-final-20261228/SHA256SUMS)包含修复前证据与不同构建的对照。脚本以各自的目录和构建哈希区分轮次。未发布，未改变锁步协议、Steam SDK 或系统配置。

## 2026-12-28 至 29 日 · 开局第 0 帧与房主交接

### 等待室和商店的分界

旧路径中，B 看到参赛名单包含自己就继续等待。若 A 已经发出开局帧、C 已经进入商店，B 仍未收到任何帧，B 在上次心跳后 4 秒可能走等待室的选主路径。[离线用例](../../client/src/steam/timeline/opening/gui/tests.rs#L497)使用正式 HostLockstep、ClientLockstep 和内存传输，仅暂扣给 B 的第 0 帧。[修复前断言失败](../../target/room-frame0-v120-20261228/before.log)，[修复后通过](../../target/room-frame0-v120-20261228/after.log)。只在这条用例中控制了单端交付顺序。

- [名单检查](../../client/src/steam.rs#L811)对等待室双方生效。有本局名单时，只有仍面向原始开局房主的参赛者允许等待。若收到名单时已经接管了空等待室或改投新房主，提示开局未同步并退房。已进入对局的一方继续走原有迁移。凭据归队走独立握手。
- [等待时钟](../../client/src/steam/room_time.rs#L47)从首次看到名单开始限时 4 秒，停止等待室选主。重复读取名单、晚到心跳不续期。先读收件箱再检查期限。真正进入商店仍需通过 [Started::poll](../../client/src/steam/timeline/opening.rs#L169) 的来源、房主、房号、席位和帧号校验。开局失败不会顺带丢弃另一局的归队凭据。
- [等待室移交](../../client/src/main.rs#L9761)更换目标前也先检查旧房主的在途帧。已排队的开局帧保留给正常校验。若本端既没看见开局名单也没收到任何开局帧，仍然无法仅凭本地信息区分未开局与原房主已对部分玩家开局。未引入新的共识或等待全员回执。

两次三机测试均为 AppID 908660、协议 119 的本地开发构建 `9B7C09F6…`，三端均正常退出。

1. [第 0 帧前](../../target/room-frame0-v120-20261228/test-v119-handoff-before-zero-20261228T155442-24d83ed-1/review.json) A 倒计时中 Q 退房，C 接管，B 转向 C。超过原倒计时仍未开局。C 重新 Enter 确认后，B/C 以两人名单开局，0–440 共 441 个共同帧的输入和 World 哈希一致。随后尝试同时离场时 B 没能通过确认框退出，控制器记录 FAIL，见下节。
2. [第 0 帧后](../../target/room-frame0-v120-20261228/test-v119-handoff-after-zero-20261228T155643-717982f-1/review.json) A 的 [Worker](../../target/room-frame0-v120-20261228/test-v119-handoff-after-zero-20261228T155643-717982f-1/A/worker.jsonl) 看到第 0 帧时请求正常关窗，A 实际执行到第 1 帧并发送 Leave。C 从第 2 帧接管，B 经快照从第 77 帧继续，匹配的快照哈希为 `2a58da819830cbe5`。B/C 的第 0 帧和第 77–2405 帧共 2330 帧输入及 World 哈希相同，无重复应用，结算一致。[录像离线校验](../../target/room-frame0-v120-20261228/test-v119-handoff-after-zero-20261228T155643-717982f-1/recordings.json) B/C 通过，A 的提前关窗片段报 `failed to fill whole buffer`。此场覆盖正常关窗，未模拟断网。

### 迁移时已打开的退出菜单

[第一场 B 的日志](../../target/room-frame0-v120-20261228/test-v119-handoff-before-zero-20261228T155442-24d83ed-1/B/stderr.log#L505)显示第一次 Enter 后 C 离开，第 516 行开始迁移，第 518 行第二次 Enter，第 523 行 B 接管。原先菜单最后绘制，按键却先交给迁移层，造成 Enter 无效，Esc 还可能误离场。

[输入分派](../../client/src/main.rs#L800)现在把已打开的菜单留在最上层，确认、取消仍走原菜单。迁移画面单独显示时保留 Esc 直接退局。交接期间不接受暂停操作，关掉被隐藏的暂停确认框。离开提示依据当前房主身份。

[修复菜单后的三机验证](../../target/room-frame0-v120-20261228/menu/test-v119-menu-at-handoff-20261228T160238-114d31c-1/review.json)在 A 关窗时让 B、C 都已处于离场确认。B 在迁移中第二次 Enter 确认，C 同时 Esc 取消。两人操作分别生效，C 接管。但 [B 按 Y](../../target/room-frame0-v120-20261228/menu/test-v119-menu-at-handoff-20261228T160238-114d31c-1/B/stderr.log) 后没有发起归队，这轮保留为 FAIL。B 正常退出时本地有一个检查点。

### 在交接过程中离开，再按 Y 归队

迁移过程中不应把未确认的进度写进归队记录。原先 [remember_unified_return](../../client/src/steam/timeline/opening/gui/returning.rs#L851) 在此时取不到已确认的房主，主菜单又复用了原有 Steam 会话，跳过了仅在新会话初始化时加载存档的步骤。因此有文件也未必出现 Y 提示。现在只在迁移中保留归队资格离场时回读 [上次确认的本局存档](../../client/src/steam/timeline/opening/gui/returning/checkpoint.rs#L104)。仍检查账号、AppID、协议、时限、文件完整性，额外核对房号和完整开局记录。读不到有效存档就不据此归队。[用例](../../client/src/steam/timeline/opening/gui/returning.rs#L129)含同一房间另一局。未改房主选举、帧格式或快照授权。

[同脚本复测](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/review.json)使用本地正式版功能构建 `3C57A7A3…`，旧失败样本保留。A 在第 270 帧请求关窗。B、C 在各自的迁移日志出现后才分别按 Enter 和 Esc。B 离开前已执行 0–267，[磁盘凭据只到 next=1](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/B/stderr.log#L335)。C 取消离开，[接管后从 271 推进](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/C/stderr.log#L361)。B 一次 Y 回到槽 2，[实际从 769 继续购物](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/B/stderr.log#L352)，[C 的快照](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/C/stderr.log#L928)与 B 核对的哈希同为 `5aa392327fad6322`。本地凭据没有覆盖新房主的对局。

- 三端退出码均为 0。A/B 共同 268 帧，A/C 共同 271 帧，B/C 共同 1905 帧（0–267、769–2405），共同部分的输入与 World 哈希逐帧相同，各端无重复帧。B 未执行的 268–768 经快照覆盖。B/C 在 2405 结算，比分、名次和 World 哈希 `2c85a2b6e373b198` 一致。
- [录像校验](../../target/room-frame0-v120-20261228/final/test-v119-menu-at-handoff-20261228T160630-9f9d6b3-1/recordings.json)中 C 的完整录像与 B 的归队后录像通过。A 关窗与 B 退局前的未完片段仍报 `failed to fill whole buffer`，不能按完整录像验收。
- [17 条针对性测试](../../target/room-frame0-v120-20261228/menu-rejoin.log)和[最终回归](../../target/room-frame0-v120-20261228/final/check.log)通过。工作区 807 通过、37 忽略，正式版及 Demo 客户端各 373 通过、3 忽略，构建及 Clippy 通过。实机只测正式版功能构建。四轮共用测试环境，各轮构建、控制及失败情况分开见[本地汇总](../../target/room-frame0-v120-20261228/verification.json)。以上目录位于本机 target 下，未随源码发布。

## 2026-12-29 · 中途离场录像的独立校验

[复查此前四轮的 12 份录像](../../target/replay-segments-v120-20261229/coverage-room-frame0-v120-20261228.json)，按各端实际执行顺序对照帧输入，12 份均相符。此前 8 份未结算录像在记录边界结束，缺少明确的结束标记。原先只有进入 Finished 才写结算尾，返回菜单时清空对局或正常关窗都会留下无法区分的 EOF。[修复前回归](../../target/replay-segments-v120-20261229/red.log)复现了 `failed to fill whole buffer`。旧文件保持原样。

现在只在确认返回菜单或正常退出时[封存片段](../../client/src/steam/timeline/opening/gui/recording.rs#L170)，不在通用析构中补标记。片段与已结算录像分别[离线校验](STEAM_LOBBY_CHAT.md#L76)。取消退出继续录制，未结算片段不另存聊天。

[三机 GUI 实测](../../target/replay-segments-v120-20261229/live/test-v119-menu-at-handoff-20261228T163712-e2916c4-1/review.json)使用 AppID 908660、协议 v119、正式版功能开发构建。三端同一 EXE 和 DLL，退出码均为 0。下表为[逐帧对照](../../target/replay-segments-v120-20261229/coverage-live.json)结果。

| 机器 | 操作 | 录像实际记录帧 | 离线验收 |
| --- | --- | --- | --- |
| A | 房主关窗 | 0–270，共 271 帧 | 片段通过，quit |
| B | 换主中确认返回菜单 | 0–269，共 270 帧 | 片段通过，menu |
| B | 按一次 Y 归队到 2 号槽位 | 快照覆盖至 759，重演 760–2405，共 1646 帧 | 归队至结算通过 |
| C | 取消离场并接管 | 0–2405，共 2406 帧，含一次接管 | 开局至结算通过 |

B 缺席的 270–759 没有补造操作。A/B、A/C、B/C 分别有 270、271、1916 帧重叠，输入和 World 哈希逐帧相同，各端无重复帧。B/C 结算一致，World 哈希 `ee27a3fceea67f03`。

- [用录制构建执行两种校验](../../target/replay-segments-v120-20261229/verification-live.json)，四份原件只通过各自适用的校验。另取 A 的副本，分别移除尾部、截断最后一帧、截断校验值、改动校验值、改动离场原因、追加字节，两种校验全部拒绝。移除尾部时最后完整记录为 270，截断末帧时为 269，两者最近校验点均为 240。未模拟实际崩溃，未尝试修复损坏录像。
- [针对性测试](../../target/replay-segments-v120-20261229/focused.log) 18 通过。[完整回归](../../target/replay-segments-v120-20261229/check.log)工作区 807 通过、37 忽略，正式版及 Demo 客户端各 377 通过、3 忽略，构建及 Clippy 通过。实机只测正式版功能构建。原始证据与[完整性清单](../../target/replay-segments-v120-20261229/SHA256SUMS)保留在本机 target。

## 2026-12-29 · 归队快捷键抢占新房间输入

[修改前三机复现](../../target/rejoin-input-v120-20261229/before/test-v119-rejoin-edit-before-20261228T224615-0833506-1/review.json)。A 建三人房，B 正常离场，依次按 `3 H ↓ T` 编辑新房备注。仅按一次 `y`、没有按回车，[B 的游戏日志](../../target/rejoin-input-v120-20261229/before/test-v119-rejoin-edit-before-20261228T224615-0833506-1/B/stderr.log)已出现旧房间第二次 LobbyEnter 和恢复到槽位 2、下一帧 1001。原先 [draw_menu](../../client/src/main.rs#L13640) 只在首页显示归队提示，但 update 先处理了 Y 和 Delete，随后才把输入交给子界面。玩家正常输入即可触发。

[输入分派](../../client/src/main.rs#L7721)改为设置（含改键）、训练设置、建房、列表和大厅先处理并返回，只有首页执行归队或忽略。Steam 回调和房间探活继续执行，不改入房、归队及锁步协议。[按键顺序回归](../../client/src/keys.rs#L480)在修改前[失败](../../target/rejoin-input-v120-20261229/red.log)。另一个独立问题是原先按大小写不敏感的快捷键匹配规则遍历了大小写两套字符。[键盘回归](../../client/src/main.rs#L15256)复现一次大写 Y 写成 [yY](../../target/rejoin-input-v120-20261229/text-red.log)。现在[文本输入](../../client/src/main.rs#L1145)匹配原字符，兼容空格键的两种表示，保留原数值限制及 IME 组字、提交去重。

[修复后第一轮](../../target/rejoin-input-v120-20261229/fixed/test-v119-rejoin-edit-fixed-20261228T225045-6b50590-1/review.json)保留控制失败。B 实际写入单个 y，没有误归队。PowerShell 输出末尾附加换行，按上次输出长度截取时跳过了紧接着的 `[cfg]` 前两个字符。以该段原始日志复核，本地 Windows PowerShell 输出长度 25526，文件前缀长 25524。控制脚本超时后正常关窗，三端退出码 0，三份录像均按中途片段校验，未验收到结算。后续脚本从本次备注输入事件定位，保留同一游戏构建。

[同一构建归队成功](../../target/rejoin-input-v120-20261229/confirmed/test-v119-rejoin-edit-fixed-watch-20261228T225344-abc97cd-1/review.json)。B 在新房备注输入 `y Delete Enter`，只写入单个 y，未加入旧房。取消创建、回到首页再按 Y 后恢复到 2 号槽位。A 发送与 B 接收的快照下一帧均为 1387，校验值均为 `5a100d19de28c63e`。B 执行 0–298、1387–2405，和 A、C 各重叠 1318 帧。A/C 的 2406 帧全部相同，三端结算一致。四份录像及两份聊天文件均通过同一 EXE 离线校验。三端返回主菜单后各自的 `after_match` 都记录归队文件数为 0，退出码均为 0。

该轮控制器在首局完成后读取 Worker 输出时将空行传给 JSON 解析器，整体控制失败，第二局未开始。用三端文件加上 PowerShell 输出附加换行均可重现。后续使用 `[Console]::Write` 输出原文，解析时只忽略空白行，仍严格检查有效事件、进程退出与检查点数量。

### 第二次建房时切页键漏读

[连续两局第一次尝试](../../target/rejoin-input-v120-20261229/consecutive/test-v119-rejoin-edit-fixed-two-20261228T225718-d5582f8-1/review.json)。B 在 0–273 离场前录制，归队从 1326 继续，到 2405 结算。第二局三端进入 B 的新房，确认默认规则、空备注、未准备。编辑到「玩法 → 收缩总时长」后，[B 日志](../../target/rejoin-input-v120-20261229/consecutive/test-v119-rejoin-edit-fixed-two-20261228T225718-d5582f8-1/B/stderr.log)依次记录 A、方向下两次、T，实际打开「伤害倍率」。控制器核验目标「总轮数」不符，在写入前停止，本轮第二局未开局。

[离线复现路径](../../client/src/steam/room_edit.rs#L158)。如果 A 的按下和释放都在两次 update 之间，轮询已看不到 A，此后两次下移从玩法组第 8 行经过暂停次数回到第 1 行。历史日志没有逐键松开和 update 的精确时序，不能认定当时一定如此。[现在按键事件](../../client/src/main.rs#L9069)直接按顺序[切换页签及上下选行](../../client/src/steam/room_edit.rs#L8)，不再由轮询重复执行。只在房间编辑界面启用，文本输入、IME 组字、系统按键重复和连接等待期间不触发。没有调整数值修改、确认购买或战斗按键。

### 最终构建的连续两局

[三机记录](../../target/rejoin-input-v120-20261229/navigation/test-v119-rejoin-edit-fixed-nav-20261228T230317-a04fa59-1/review.json)使用正式版功能开发构建，AppID 908660，协议 v119，EXE SHA-256 `F77857F0AFC820C6400F061DD1DF279ADAAAE99B760E7A3FD5B4B310A920A40F`。每机同一进程连续两局，测试使用隔离配置和窗口消息，未切换账号。B 在第一局测试备注与 Delete 后主动按 Y 归队，第二局在相同按键序列下正确切到总轮数，设置为 1 后才发布房间规则。

| 核查项 | 第一局 | 第二局 |
| --- | --- | --- |
| 房主 / A、B、C 槽位 | A / 0、2、1 | B / 1、0、2 |
| 首轮商店 / 初始金 | 18 秒 / 20 | 16 秒 / 25 |
| A、B、C 实际执行帧数 | 2406、1321、2406 | 2286、2286、2286 |
| 共同帧输入和 World 哈希 | A/C 2406，涉及 B 的各 1321 帧均一致 | 三端 0–2285 全部一致 |
| 三端结算 World 哈希 | `db88fe0ca507a03d` | `c7ef9839ba673579` |
| 聊天记录中的 C | 仅 73159，槽位 1 | 仅 87341，槽位 2 |

B 首局本地执行 0–269、1355–2405，缺席区间由快照接续，未计入实际执行帧。每局结束回主菜单后各端归队文件数均为 0。第二局建房初始为默认规则，备注为空，三人未准备。两局房号、种子不同。三端在各自参与的帧范围内无重复、无缺口，结算、排名一致。进程退出码均为 0。两局共 7 份录像（含一份主动离场片段）、4 份可选聊天文件按类型离线校验通过。A 未启用聊天录制，B、C 启用。日志前缀 [host/client 由启动参数决定](../../client/src/main.rs#L15012)，第二局实际房主与槽位依据建房事件和三端开局名单判定。

跨房清理的源码边界如下。

- [回菜单](../../client/src/main.rs#L9309)收回 Transport、清空原席位、结算标记及聊天状态。[进房](../../client/src/main.rs#L11275)再次重置就绪和倒计时。[建房](../../client/src/main.rs#L10288)从本机规则或默认值建立草稿并清空备注。
- [SteamSession::adopt](../../net-steam/src/session.rs#L649)在复用会话时切换到无房间状态。[Transport](../../net-steam/src/transport_steam.rs#L211)清空应用收发队列和成员历史，[聊天收件箱](../../net-steam/src/lobby_chat.rs#L76)按房号清空并拒绝异房消息。未声称已撤回交给 SDK 的包。
- 独立待验证项。好友覆盖层产生的[加入请求](../../net-steam/src/session.rs#L577)通过共享队列保留，[主菜单处理邀请](../../client/src/steam.rs#L1428)先于键盘子界面。需要验证对局中点加入、之后返回菜单，以及建房输入时接受邀请，是否引发延后的进房或残留编辑状态。本轮未实测接受好友邀请，不把它归为已复现问题。

[最终回归](../../target/rejoin-input-v120-20261229/navigation-check.log)工作区 808 通过、37 忽略，正式版与 Demo 客户端各 381 通过、3 忽略，构建和 Clippy 通过。[针对性测试](../../target/rejoin-input-v120-20261229/navigation.log) 55 通过。未实测 Demo、实体键盘的中文输入法或覆盖层邀请。保留了[分轮结果](../../target/rejoin-input-v120-20261229/summary.json)、[仅本次差异](../../target/rejoin-input-v120-20261229/this-round.patch)及[完整性清单](../../target/rejoin-input-v120-20261229/SHA256SUMS)，均在本地 target。

## 2026-12-29　加入请求的有效期与连续交接后的空备注

接上节的独立待验证项。Valve 的 [GameLobbyJoinRequested_t](https://partner.steamgames.com/doc/api/ISteamFriends#GameLobbyJoinRequested_t) 与 [GameRichPresenceJoinRequested_t](https://partner.steamgames.com/doc/api/ISteamFriends#GameRichPresenceJoinRequested_t) 分别表示用户尝试加入大厅、通过好友状态加入游戏或接受游戏邀请。只收到一份普通邀请不会触发这里的切换。

### 收到请求时处理，忙碌时不留到下一局

原先每帧都会分发 Steam 回调，只有主菜单会从共享队列取出一条请求。对局归还 Transport 后队列仍在，旧点击可能会在退房后重新执行。切换时只关了建房入口，编辑器和输入框也可能留在新房。

- [两个回调共用的写入口](../../net-steam/src/session.rs#L71)只保留同批最后一个有效目标。允许好友 ID 缺省。运行中和[冷启动](../../client/src/main.rs#L14651)共用[房号格式检查](../../net-steam/src/lobby.rs#L73)，拒绝零、带符号及缺分隔符的连接串。格式合法不授予进房资格。
- [每次更新](../../client/src/main.rs#L7585)在分发后立即从 [Transport](../../net-steam/src/transport_steam.rs#L164) 取出目标，生命周期只到本帧结束。连接中、取消连接、等待室、对局等分支不会重放。只有[空闲菜单](../../client/src/main.rs#L7708)会[收起编辑器、设置及训练面板](../../client/src/steam.rs#L1419)，丢弃未确认的草稿，保留本机偏好和归队记录。仍通过[查房](../../client/src/main.rs#L10965)与[入房后再校验](../../client/src/main.rs#L11078)。不承诺拦截尚未由 Steam 分发、跨帧才送达的独立回调。

### 真实三机对照，等待室 A → C → B

steamworks 0.13.1 的 `src/matchmaking.rs:142–151` 将空字符串过滤为 `None`。客户端以前只在 `Some` 时更新显示值，房主清空备注后，旁观的客户端仍会保留旧文本。接管后再次打开编辑器会把旧值复制进可保存的草稿。房间名缺失时也不应借用上一个房间的文本。

[文本更新](../../client/src/steam/room_edit.rs#L64)现在允许读到空值，人数上限暂缺仍保留当前房间容量。客户端在[进房](../../client/src/main.rs#L11270)、[等待室更新](../../client/src/main.rs#L9995)和[成为房主前](../../client/src/main.rs#L9861)读取本房间的当前值。没有修改房主写入协议。

| 正式版 GUI 构建 | A 设置 | C 接任后读到 | C 清空并保存 | B 接任后按原值确认 | 进程退出 |
| --- | --- | --- | --- | --- | --- |
| [修改前](../../target/steam-invite-v120-20261229/before/test-v119-room-note-before-20261228T234257-b235dcd-1/controller.jsonl) | 241 | 241 | 空 | 241，复现 | 三端 0 |
| [修复后](../../target/steam-invite-v120-20261229/fixed/test-v119-room-note-fixed-20261228T234528-442d01c-1/controller.jsonl) | 241 | 241 | 空 | 空，通过 | 三端 0 |

使用 AppID 908660，双方构建均使用协议 119。验证只到 B 编辑框内未改动的文本，随后放弃草稿，没有让 B 把旧值重新发布。修复后 A 有一次 Steam 网络服务线程等锁 106 ms 的警告，未见其阻断交接。

### 本地投递加入请求，后续使用真实三机 Steam GUI

[隔离副本](../../target/steam-invite-v120-20261229/fixture.py)仅在 B 把 `JoinRequest` 直接放入游戏的回调收件队列。未发送邀请，未点击 Steam 覆盖层，未验证 Steam 实际分发这两类回调的延迟。带测试入口的 EXE 仅位于本地 target。三端使用同一份隔离构建。与上面的正式版构建分开记录。

1. B 在创建房间的备注输入框编辑 `472`，接到第一条请求。下一帧查房期间及进入 A 的等待室后各投递一次重复请求。首次查房时编辑器已关闭，进房后备注为空，B 正常准备并退出。回到主菜单时队列为空，未自动重进。
2. A、C 不满员手动开局，B 没有参赛。B 再从建房编辑器尝试加入，客户端在 `JoinLobby` 前拒绝，提示「对局已开始，仅限原玩家归队」。[B 原始日志](../../target/steam-invite-v120-20261229/simulate/test-v119-local-join-event-20261228T234944-cb11c51-1/B/stderr.log)共两次查房、一次成功入厅，未进入统一帧。三端退出码 0。
3. [录像与日志校验](../../target/steam-invite-v120-20261229/replay-audit.json)中，A、C 各自的输入哈希与各自录像一致，两端 seq 0–2386 逐帧一致，结算 World 哈希同为 `e2b645b59d70ddc8`。用普通修复版验证隔离版录像时触发[构建隔离检查](../../client/src/steam/timeline/opening/gui/recording.rs#L325)，改用原录制构建后两份均通过。两端退出回主菜单。

[回归检查](../../target/steam-invite-v120-20261229/check.log)工作区 811 通过、37 忽略，正式版与 Demo 各 385 通过、3 忽略，构建和 Clippy 通过。[启用 Steam 的 net-steam 测试](../../target/steam-invite-v120-20261229/steam.log) 44 通过、1 忽略。[修改前失败](../../target/steam-invite-v120-20261229/note-red.log)与[修改后测试](../../target/steam-invite-v120-20261229/note-green.log)另存。菜单分派的两条测试是源码结构检查，未将其计为覆盖层实测。

三轮 [原始证据索引](../../target/steam-invite-v120-20261229/summary.json)、[本轮差异](../../target/steam-invite-v120-20261229/this-round.patch)与[完整性清单](../../target/steam-invite-v120-20261229/SHA256SUMS)位于本机。仍待人工确认实际覆盖层点击、焦点切回及输入法交互。

## 2026-12-29 · 等待室房主离开后立即有人补位

### 复现与修复

A 建两人房，B 进房并准备。A 按 Q 离开，C 立即用房号加入。B 已经能看到 Steam 当前成员 B、C，但在旧房主心跳静默约 4 秒期间，P2P 目标仍然指向 A。[槽位表构造函数](../../net-steam/src/lobby.rs#L31)总会把传入的房主插入槽 0。旧版等待室把 A 和新成员列表拼成了三个人，并在接管时用这份显示缓存扩大了容量。之后名单虽刷新，[HostLockstep 创建时](../../net/src/lockstep.rs#L351)确定的客位数仍为 2。[开局判断](../../client/src/steam/timeline/opening.rs#L112)因此需要房主手动确认。这个场景只需正常离开和正常加入。

- [名单校验](../../client/src/steam/room_edit.rs#L31)只接受包含房主与本人的有效、不重复成员列表。暂时不一致时保留上次视图，不把过期房主和新成员拼在一起。
- [确认新房主](../../client/src/main.rs#L9810)后，接管与改投新房主共用[同一份槽位表](../../client/src/main.rs#L9664)。[新房主](../../client/src/main.rs#L9866)根据刚确认的成员数量与房间上限创建锁步对象。保留迟到第 0 帧的检查，未改变对局中的归队资格或迁移协议。Steam 分别提供[当前房主](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner)、[实际成员](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetNumLobbyMembers)与[人数上限](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyMemberLimit)，不假设三次读取是原子操作。
- 等待移交时原有房间更新暂停。接管前仍以客户端身份[最后读一次规则](../../client/src/main.rs#L9869)，完整的新规则会[撤销旧准备](../../client/src/steam/room_edit.rs#L129)。[同一帧的 U、按钮点击或回车](../../client/src/main.rs#L10041)不再确认尚未展示的规则。只覆盖接管时已可读的更新，不保证找回从未送达的配置。

### 三机 Steam GUI 对照

AppID 908660，正式版功能组合的开发构建，协议 119。脚本经 SSH 驱动真实窗口，A 设置初始金 25、首轮购物 16 秒、总轮数 1。B 接管后保留自己的准备，C 必须自己准备。旧构建与新构建分别核对三端 EXE、DLL 和账号。三机参与等待室，只有 B、C 参与对局。

| 场景与本机证据 | B 看到的到场客人 / 客位 | 双方准备后的实际行为 | B、C 结算 World 哈希 |
|---|---|---|---|
| [修复前两人房](../../target/room-handoff-v120-20261229/before/test-v119-fast-refill-before-20261228T235632-215db83-1) | 1/2 | FAIL。出现三人名单，连续 8.155 秒倒计时为零，回车后才开始 | `a2649b5b6a647956` |
| [修复后两人房](../../target/room-handoff-v120-20261229/fixed/test-v119-fast-refill-fixed-20261229T044121-2af615a-1) | 1/1 | PASS。接管时成员 2、容量 2，未按回车，倒计时采样 4.84、2.80、0.77 秒 | `7ab4304e349b9b2a` |
| [修复后四人房](../../target/room-handoff-v120-20261229/spare/test-v119-fast-refill-spare-20261229T044408-0d687d3-1) | 1/3 | PASS。接管时成员 2、容量 4，连续 8.140 秒未自动开局。房主回车后倒计时 | `bed732c2993203cd` |

等待时长取 B 本机首末两条已准备且倒计时为零的采样差，属于观测下限。每轮单独比较 B、C，跨轮种子不同。两人分别为槽 0、1，战斗从第 1140 帧开始，0–2266 逐帧输入哈希和各自 CBR 一致，结算金均为 35。使用各自录制构建的 `--verify-replay` 校验，6 份均通过。A 无对局帧。三轮 9 个进程退出码均为 0。仅修复后两人房的三端在返回主菜单后各记录一对 `Invalid pipe handle specified` 和 `PostConnectionStateMsg failed to read result code`，本轮未见对应游戏功能失败。

[原始证据汇总](../../target/room-handoff-v120-20261229/summary.json)、[回放与逐帧核对脚本](../../target/room-handoff-v120-20261229/verify.py)、[本轮代码及文档差异](../../target/room-handoff-v120-20261229/this-round.patch)、[完整性清单](../../target/room-handoff-v120-20261229/SHA256SUMS)在本机。原构建 EXE `168CC9A9…7356`，修复后两组均为 `A10F2C75…BF2F`。

### 覆盖范围和剩余问题

- [两条先失败的名单回归](../../target/room-handoff-v120-20261229/red.log)已通过。另加[交接时规则与准备](../../client/src/steam/room_edit.rs#L300)、[新旧槽位与满员判定](../../client/src/steam/timeline/opening/gui/tests.rs#L34)测试。[针对性测试](../../target/room-handoff-v120-20261229/green.log) 31 通过。[常规检查](../../target/room-handoff-v120-20261229/check.log)工作区 811 通过、37 忽略，正式版和 Demo 各 389 通过、3 忽略。三种组合的构建及 Clippy 通过。[Steam 适配层](../../target/room-handoff-v120-20261229/steam.log) 44 通过、1 忽略。
- 实测中 B 在 A 退出前已读到自定义规则。交接等待期间才收到规则、规则更新与按键同帧的场景只核对了离线逻辑及[代码调用顺序](../../target/room-handoff-v120-20261229/ui-verification.log)，未人为精确对齐实机时序。未测试强退、断网或对局中迁移。
- 下一项独立风险。Steam 文档提到入房时旧房主恰好离开，新加入者可能直接成为房主。检查[入房时取 owner](../../net-steam/src/session.rs#L1075)、[普通加入创建 ClientLockstep](../../client/src/main.rs#L11178)及[相同目标直接返回](../../client/src/main.rs#L9836)的组合。若客户端一开始就以自己为目标，可能一直等不到房间心跳。此次 B 已经在房里，不覆盖该极短窗口。应先做离线反例，并保持已开局拒绝普通加入的限制。

## 2026-12-29 · 普通加入时自己已经是房主

### 已复现并修复

[Steamworks 的 GetLobbyOwner 说明](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner)明确提到原房主恰好离开时，加入者可能直接成为 owner。游戏在 [SteamSession::finalize_lobby](../../net-steam/src/session.rs#L1075) 已于入房后读取房主，[host_steam_id](../../net-steam/src/session.rs#L1103) 返回这次入房的槽 0。旧逻辑即使读到自己，也按“加入房间”操作创建了指向自己的 ClientLockstep。房间准备上行因此发回了自己，无人产生房主心跳。进入等待后，当前目标与 Steam 房主又相等，旧逻辑只等待心跳恢复。

- 保留[实际入房时的对局准入检查](../../client/src/main.rs#L11093)及版本校验。普通加入用[本次入房确认的房主、本人和实际成员](../../client/src/main.rs#L11190)决定角色，不依赖搜索列表，不增加每帧房主轮询。
- [角色判断](../../client/src/steam/room_edit.rs#L49)若发现房主是自己，直接走[等待室接管](../../client/src/main.rs#L9878)。与已有客户端升为房主共用读取房名、备注、容量、锁和槽位的路径，不重发自己的建房偏好，不先向自己发送准备包。若新加入者接管时缺少完整规则或 Steam 后端离线，则提示无法确认房间状态并退出，不用临时默认值开局。房主或本人不在成员表时也拒绝普通入房。普通客人仍可等迟到的规则。
- [已开局](../../client/src/steam.rs#L258)只允许原参与者凭有效记录归队。持有归队凭据时先走 [recovery_host](../../client/src/rejoin.rs#L49)，不能因自己是大厅房主转为对局房主。[迟到的已开局名单检查](../../client/src/steam.rs#L811)保留。未更改帧协议或 Steam 发送策略。

### 实测条件和结果

两轮隔离对照均使用 AppID 908660、协议 119 和相同的三台机器及账号。A 建两人房，改为一轮、初始金 25、首次购物 16 秒。B 收到真实 LobbyEnter 后仅暂缓消费成功结果，保持 Steam 回调运行。A 看见 B 后按 Q 离开。此时 B 才执行正常的 tick_lobby 和入房逻辑，最后 C 正常加入。两次均实读到 Steam owner、初始槽 0、本机 SteamID 和仅剩的成员都是 B。未设置房主、未伪造回调。此方法稳定复现处理顺序，不能据此估计自然发生概率。

| 场景与原始证据 | B 的角色与现象 | 开局、结算 |
|---|---|---|
| [修复前隔离构建](../../target/owner-on-entry-v120-20261229/before/test-v119-join-owner-before-20261229T050200-ae402d1-1) | 客户端目标为自己。B 等待 30.026 秒、C 等待 30.013 秒后分别进入无心跳等待 | FAIL，0 帧，未生成录像 |
| [修复后隔离构建](../../target/owner-on-entry-v120-20261229/fixed/test-v119-join-owner-fixed-20261229T050555-52e9c34-1) | B 为房主，无客户端目标。初始 1 人、容量 2，继承金币与轮数 | PASS，自动开局，B、C 的结算 World 哈希同为 `fe087a5726573864` |
| [普通开发构建，无探针](../../target/owner-on-entry-v120-20261229/normal/test-v119-join-owner-normal-20261229T050845-8245d0c-1) | B 先正常入房准备，A 离开、C 补位。B 静默 4.017 秒后按原流程接管，成员 2、容量 2 | PASS，自动开局，B、C 的结算 World 哈希同为 `88eed29a9f8da820` |

修复后两轮均为三机参与等待室，B 和 C 两人进入对局。两局各自校验 0–2266 输入序号连续且逐帧一致，战斗起始帧 1140，结算金币均为 35。按各自录制构建独立验证 4 份 CBR 全部通过。三轮 9 个进程退出码均为 0，旧版未能开局仍按功能失败记录。

旧版 B 的 stderr 另有 745 条对端是自己的会话失败日志和 747 条 `Unlinking connection in state 1` 断言。这些是日志条数，不代表独立连接数，也不能据此推断历史退出异常的成因。修复后相同时序下两项均为零。

### 校验和边界

- [两条旧逻辑失败用例](../../target/owner-on-entry-v120-20261229/red.log)均已通过，另加了[归队优先于等待室接管](../../client/src/steam/room_edit.rs#L347)的回归。[针对性检查](../../target/owner-on-entry-v120-20261229/green.log) 37 通过。[常规构建、测试与 Clippy](../../target/owner-on-entry-v120-20261229/check.log)通过，工作区 811 通过、37 忽略，正式版与 Demo 各 392 通过、3 忽略。[Steam 适配层](../../target/owner-on-entry-v120-20261229/steam.log) 44 通过、1 忽略。[仅 steam 特性下的相关测试](../../target/owner-on-entry-v120-20261229/steam-only.log) 24 通过。
- 两个隔离工作区最初复用了同名缓存产物。核对时发现哈希未变，未作为修复版部署。使用独立二进制名后，旧探针 EXE 为 `6E64B008…DE39`，修复探针为 `807CA56D…6DB5`，普通开发构建为 `D3DC6765…FF3F`。每轮三端由 Worker 对照清单校验。每轮间隔离，完整 SHA-256 见[汇总](../../target/owner-on-entry-v120-20261229/summary.json)。
- [源码比对](../../target/owner-on-entry-v120-20261229/source-audit.json)覆盖 58 个客户端 Rust 文件。[修复前](../../target/owner-on-entry-v120-20261229/before/fixture.patch)和[修复后](../../target/owner-on-entry-v120-20261229/fixed/fixture.patch)添加相同的处理时机控制和观测代码。普通构建未带这些代码。控制脚本只控制本次新启动的测试窗口。历史目标目录内其他构建没有用于判定。
- [本轮差异](../../target/owner-on-entry-v120-20261229/this-round.patch)、[日志及录像验证脚本](../../target/owner-on-entry-v120-20261229/verify.py)和[完整性清单](../../target/owner-on-entry-v120-20261229/SHA256SUMS)保存在本机。本轮不覆盖真实网络断开、已开局迁移或归队实机测试。

## 2026-12-29 · 等待室准备失效与取消后重新倒数

### 会影响玩家的情况

- 玩家按 U 后客户端卡住，Steam 名单和旧输入占位仍在。原先单次准备可以一直有效，房主满 5 秒就能开局。[现在按槽位记录准备](../../net/src/lockstep.rs#L52)，[房主在等待室收包时](../../net/src/lockstep.rs#L1420)以本机单调时间检查 3 秒有效期。到期撤销旧倒计时，保留席位和连接。持续发送且符合当前规则的准备消息可以重新触发满员 5 秒倒数。未满员时要房主再次确认。没有新增数据包、参与者驱逐或战斗期等待。
- 房主一次收到取消和重新准备，原先只保留最后一个值。现在保留最终意向，同时让[开局检查](../../net/src/lockstep.rs#L1726)和名单广播先看到这次取消。客户端一次收齐多份名单时也[保留中途取消的事实](../../net/src/lockstep.rs#L2352)，不会复用旧倒计时。
- 三机实测还抓到本机已取消却用上次名单又显示一次 5 秒的情况。现在[键盘和鼠标走同一处切换](../../client/src/main.rs#L10056)，鼠标点击同次更新也会发准备状态。[本机未准备时清除满员与手动倒计时来源](../../client/src/steam/room_edit.rs#L79)，继续处理房主发来的权威开局帧。

### Steam GUI 对照

本机工作目录为 [room-ready-v120-20261229](../../target/room-ready-v120-20261229/)，基于 e7be090 加本地已有修改。AppID 908660，正式版功能的调试构建，关闭音频。A 为房主。下列各局都核对了三机实际账号、房号、进程加载的 EXE/DLL 文件哈希与退出码。每局独立比较参战端的完整帧序号、输入哈希、World 哈希和结算数据，不跨局比较随机种子。

| 样本 | 实际情况 | 参战端结果 |
|---|---|---|
| [before](../../target/room-ready-v120-20261229/before/audit.json) | 隔离副本中 B 发一次准备后暂扣后续 8 秒的准备消息。房主未取消，在 B 恢复前就发了第 0 帧。准备检查 FAIL | A/B/C 各 2,286 帧一致 |
| [fixed](../../target/room-ready-v120-20261229/fixed/audit.json) | 相同暂扣，房主仍见两位客人，准备人数从 2 降为 1，恢复后重数。B、C 各两次倒数 | A/B/C 各 2,286 帧一致 |
| [normal](../../target/room-ready-v120-20261229/normal/audit.json) | 无注入。B 按 U 准备、取消、再准备。房主正确取消，B 多显示一次倒数，C 两次。这个残留显示问题在下一版修复 | A/B/C 各 2,286 帧一致 |
| [depart](../../target/room-ready-v120-20261229/depart/audit.json) | 相同普通构建。倒数期间 C 按 Q，B 从槽 2 调整到 1。等过 6 秒仍未自动开局，A 按回车确认后开局 | A/B 各 2,267 帧一致，C 无开局帧 |
| [mixed](../../target/room-ready-v120-20261229/mixed/audit.json) | 最终普通构建。B 两次 U 后点击三次按钮。A 取消两次，仅开局一次，B、C 各有三次有效倒数。未准备期间无误倒数 | A/B/C 各 2,286 帧一致，最终 World 哈希 910873daefaabfef |

五局合计 14 份 CBR 与各自输入日志一致，使用各自构建的回放验证均通过。15 个进程退出码均为 0。fixed 的 A 记录一次 Steam 线程等锁 99 ms，mixed 的 C 在返回菜单后有 Invalid pipe handle 和 PostConnectionStateMsg 断言。两者均没有在这些对局中造成已观测的不同步。

### 非对局样本和限制

- [鼠标投递对照](../../target/room-ready-v120-20261229/mouse-evidence.json)单独保留。final 的三机脚本等待鼠标取消超时，未开局，退出码均为 0。随后两轮用同一份带位置日志的 A/B 两机副本。pointer 中脚本投递 (666, 244)，游戏读到 (999, 367)，三次都落在按钮外。pointerdpi 中 B 窗口为 144 DPI，仅在测试脚本投递鼠标消息时临时使用与取尺寸相同的线程 DPI 上下文并恢复，三次都命中。mixed 复用 final 的原 EXE，不含定位日志。未调整系统缩放。
- pointer 中 B 已按 Q 退回菜单，脚本请求正常关闭窗口后真实退出码为 1，未见看门狗或 panic，原因未确定。该轮 A 有 IPC 断言，退出码 0。pointerdpi 两端退出码 0。这三轮均未进入对局，不计入帧同步验证。
- 本轮只控制准备消息和窗口输入。3 秒按房主实际处理消息的时间计算，无法识别仍在传输队列中的旧消息年龄。没有验证真实断网、已开局迁移、同毫秒键鼠并发或实体鼠标。不能把脚本投递坐标偏差套用到玩家日常操作。
- [两条原反例](../../target/room-ready-v120-20261229/red.log)先失败。现有[四条开局测试](../../client/src/steam/timeline/opening/gui/tests.rs#L249)与[本地倒计时测试](../../client/src/steam/room_edit.rs#L434)通过。[最终回归](../../target/room-ready-v120-20261229/final-check.log)工作区 811 通过、37 忽略，正式版和 Demo 各 397 通过、3 忽略，三组 Clippy 均通过。[Steam 适配层](../../target/room-ready-v120-20261229/steam.log)44 通过、1 忽略。
- [各阶段汇总和原始路径](../../target/room-ready-v120-20261229/summary.json) · [临时副本核对](../../target/room-ready-v120-20261229/source-audit.json) · [本轮差异](../../target/room-ready-v120-20261229/this-round.patch) · [完整性清单](../../target/room-ready-v120-20261229/SHA256SUMS)。本机 target 下的附件不随源码提交。

## 2026-12-29 · 倒计时末段按 Q 退房

等待室客人按 Q 时，旧代码直接退 Steam 大厅。如果房主刚收到客人的准备心跳，3 秒有效期仍足以跨过倒计时最后两秒。只要房主的成员名单还没变，就有可能让已经退出的客人占用本局席位。即使剩余两端逐帧一致，本局名单也可能出错。

[客人退房入口](../../client/src/main.rs#L9981)在连接仍绑定时先发一次已有的 [Leave](../../net/src/lockstep.rs#L2035)，随后照常退厅。沿用房主的[发送人校验](../../net/src/lockstep.rs#L1002)、[处理 Leave](../../net/src/lockstep.rs#L1602)和[清除该席准备状态](../../net/src/lockstep.rs#L1035)。[开局资格检查](../../net/src/lockstep.rs#L1726)未通过，[倒计时](../../client/src/steam/timeline/opening.rs#L96)随即作废。没有新增协议、重试或等待。发包失败仍允许玩家退出并打印错误。

| 三机 Steam GUI 场景 | 实际观察 | 录像和结算 |
|---|---|---|
| before · 修复前隔离副本 | C 按 Q 时本机剩 1.183 秒，暂缓退厅 2300 ms。A 没收到 Leave，直接以 A、C、B 三人开局。C 已返回菜单 | A、B 一致 2286 帧，结算有三席。复现错误 |
| fixed · 修复后相同注入 | C 本机剩 1.167 秒，暂缓退厅 2301 ms。A 先收 Leave、取消倒计时，随后才观察到 Steam 名单 3 → 2。B 从槽 2 补到槽 1 | A 再确认后 A、B 一致 2267 帧，结算有两席 |
| normal · 修复后普通构建 | 没有延迟钩子。A 也按相同顺序撤销开局，等待至少 6 秒没有沿用旧确认 | A 再确认后 A、B 一致 2267 帧，结算有两席 |
| handoff · 普通构建，原房主退出 | A 在倒计时中按 Q，C 接任，B 重新绑定。C 第一次确认后 B 撤销准备，再准备后又等 5.5 秒，未自动开局 | C 再确认后 C、B 一致 2267 帧，结算有两席，两份录像文件 SHA-256 相同 |

四轮均核对同轮三端部署文件、登录身份和真实进程退出码，12 个进程均为 0。每轮留下的两端从第 0 帧到结算逐帧核对输入和世界哈希，8 份录像逐帧对应本机记录，均通过各自构建的回放校验。退房方没有开局帧或本轮录像。before 判定开局名单错误，不能因对局已完成改判通过。

- before、fixed 只在[隔离副本](../../target/room-quit-v120-20261229/fixture.py)中让 C 在调用 LeaveLobby 前停住应用线程，构造准备状态仍有效、Steam 仍列为成员的窗口。两轮钩子相同，不能用 2300 ms 估算 Steam 的实际传播延迟。normal、handoff 用同一个无钩子的正式版 GUI 测试构建，AppID 908660，无战斗故障注入。
- [离线边界](../../client/src/steam/timeline/opening/gui/tests.rs#L186)覆盖最后 0.25 秒收到 Leave、原槽位补位后旧身份的重复 Leave，以及第 0 帧提交后才收到 Leave。最后一种情况只标记该席离线，保留已提交的名单。若退厅和 Leave 均未及时被房主观察到，仍可能带着原名单开局。没有验证突然断网或同一账号快速离开重入。
- [离线回归](../../target/room-quit-v120-20261229/check.log)工作区 811 通过、37 忽略，Steam 正式版和 Demo 各 399 通过、3 忽略，三组 Clippy 全通过。构建有缓存硬链接失败后转为复制的警告。
- [四轮证据与录像核验](../../target/room-quit-v120-20261229/all-cases.json) · [源码对照](../../target/room-quit-v120-20261229/source-audit.json) · [本轮差异](../../target/room-quit-v120-20261229/this-round.patch) · [校验清单](../../target/room-quit-v120-20261229/SHA256SUMS)。本机 target 下的附件不随源码提交。

## 2026-12-29 · 同账号重进房间与对局中短时静默

### 等待室重进

沿用上一轮普通构建。C 在满房倒计时末段按 Q，仍用同一进程从列表选回原房。控制器先核对列表中只有本轮房号。A 收到 Leave 并取消开局，B 的槽位从 2 改到 1 再回 2，C 初次上报未准备。控制端确认 C 回来后，继续观察 6.83 秒均未开局，C 再按 U 后三端完整执行 0–2285 帧。没有改动入房协议。

[同账号回归](../../client/src/steam/timeline/opening/gui/tests.rs#L149)让房主两次采样的名单相同，在一次收包中依次收到 Leave、重进后的未准备及再次准备。旧倒计时剩 0.25 秒时作废，必须完整倒数 5 秒。这个合并到达顺序只在离线用例中构造。[Steam 可靠消息](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages#SendMessageToUser)对同一对端、同一通道上实际收到的可靠消息保证顺序。[退房通知](https://partner.steamgames.com/doc/api/ISteamMatchmaking#LeaveLobby)通过另一路大厅回调送达。未验证两个通知都缺失的情形。

### 看得到比赛却无法操作

[统一帧客户端](../../client/src/steam/timeline/opening/gui.rs#L506)在商店发空闲输入和购买指令，战斗中发玩家输入。房主[按静默时间断开席位](../../client/src/steam/timeline/opening/gui.rs#L453)。旧代码重新收到合法 Input 后会继续发帧，但席位仍处于离线状态，生成权威帧时持续用空输入替换命令。玩家能看到其他人移动，自己的购买却不会成交。三端逐帧一致也检测不到这种错误。

| 对照 | A 观察到 C 静默时的下一帧 | C 恢复在线时的下一帧 | C 买鞋、学习 S008 | 结算金币，槽序 A、C、B |
|---|---|---|---|---|
| 修复前 | 308 | 直到结算仍离线 | 提交两笔，成交 0 笔 | 35、35、16 |
| 修复后 | 307 | 312 | 540、591 帧各成交一次 | 35、16、16 |

两轮均为真实 Steam 三机 GUI。仅在[隔离副本](../../target/room-same-user-v120-20261229/post-fixture/fixture.patch)中让 C 应用线程执行完第 120 帧后睡眠 3120 ms，本机日志所示约 3120 和 3121 ms。B、C 均等各自到达第 500 帧才投递相同键序，B 两轮均成交两笔。两轮分别核对三端 2286 帧输入、世界哈希、录像及结算。两轮种子与实际按键帧不同，不逐帧跨轮比较。这模拟主循环卡顿，未切断真实网络。修复后 A 的在线名单在 307–311 帧期间缺 C，未单独抓取每一包的网络投递时间。

- [席位状态](../../net/src/lockstep.rs#L82)区分在线、输入超时、已离开。通过[发送者身份检查](../../net/src/lockstep.rs#L1020)后，仅统一帧 Steam 实际参赛者能以空闲心跳或符合当前阶段、轮次的操作[恢复短时静默](../../net/src/lockstep.rs#L1157)。先按顺序发回从停止广播起缓存的帧和当前暂停状态，再接纳第一笔操作。没有替换 World、跳帧或为玩家补造操作。
- [明确离开](../../net/src/lockstep.rs#L1602)、迁移时缺席的旧房主、待归队席位和已超出帧缓存的缺口不能靠普通输入恢复。开局后丢弃迟到的等待室 RoomState。保留原有 ReconnectReq 与快照流程。缓存默认 60 帧，计数从停止广播起算，不能把它理解成任意网络故障都可在固定秒数内恢复。
- [原始反例](../../target/room-same-user-v120-20261229/red.log)和[两个边界反例](../../target/room-same-user-v120-20261229/edge-red.log)都已转为通过。[五条网络回归](../../net/src/lockstep/dispatch_tests.rs#L334)覆盖首笔购买、缓存边缘和战斗停止指令、主动离开及超窗后归队、错过解除暂停、旧房主迟到输入。60 帧边界、错过解除暂停及旧房主反例只做了离线验证。
- 修复轮 C 的 stderr 第 18 行有服务线程等待 189 ms 的警告，出现在第 0 帧前。该轮 A、B、C 的 PostConnectionStateMsg 断言均在返回菜单的日志之后。记录输出顺序，无法据此确定原生事件的精确发生时刻或原因。

### 普通构建归队与回归

无停顿钩子的统一帧正式版 GUI 测试构建。商店时长设为 25 秒。B 从退出菜单离开，A 明确收到第 2 号席位的 Leave。B 在主菜单按 Y 归队，A、B 的快照下一帧均为 834，校验值均为 `54a4c04cf525a55c`。B 在第 1088、1144 帧买鞋、学习 S008，各成功一次。A、C 完整执行 0–2825 帧，B 执行 0–271、834–2825 共 2264 帧，重叠区间逐帧一致。缺席期间的 562 帧由快照接续，不计入 B 实际执行帧。四份录像含离开片段都通过校验。控制器的 leave_received 字段在开局时采集，仅表示等待室阶段，局内离开以原始日志为准。

- 四轮合计 12 个进程真实退出码均为 0。修复前卡顿轮操作验收失败，保留全部证据。四轮 AppID 均为 908660，未测试 Demo 联机、真实断网或长时间失联后的客户端提示。
- [全量回归](../../target/room-same-user-v120-20261229/full-check.log)工作区 816 通过、37 忽略，其中 net 158 通过、11 忽略。Steam 正式版与 Demo 各 400 通过、3 忽略，三组 Clippy 全部通过。构建有硬链接不可用后改为复制的缓存警告。
- [四轮证据与文件路径](../../target/room-same-user-v120-20261229/all-runs.json) · [本轮差异](../../target/room-same-user-v120-20261229/this-round.patch) · [完整性清单](../../target/room-same-user-v120-20261229/SHA256SUMS)。本机 target 下的附件不随源码提交。

## 2026-12-30 · 长停顿超出补帧缓存，手动归队

**已复现并修复。** 玩家卡顿较久时，其余人仍在对局，本机却会在等待超时后将本局记为结束，删掉可用的归队记录。相同的卡顿下，玩家提早按 Esc 可以保留记录，画面却写着“放弃本局”。

- [房主静默判定和短缺口补发](../../net/src/lockstep.rs#L1135)在约 3 秒没收到输入后停止向该槽位广播。60 帧缓存只需覆盖从首次停止发送起缺少的连续帧。缓存不够时保留原限制，不凭一条迟到的输入恢复槽位。
- [客户端检测](../../client/src/steam/timeline/opening/gui.rs#L475)在收不到新帧时进入交接等待。原房主仍在且缺少离开证据，不能据此选新房主。旧逻辑在等待满 25 秒时调用 `fail_unified`，沿 `reset_to_main_menu(false)` 删除了还有效的归队记录。
- [交接等待超时](../../client/src/steam/timeline/opening/gui/migration.rs#L247)现在以最后实际执行的状态结束本地录像片段，标为返回菜单，不计结算。随后调用 [reset_to_main_menu(true)](../../client/src/main.rs#L9311)。此时仍在交接中，[remember_unified_return](../../client/src/steam/timeline/opening/gui/returning.rs#L851) 只读取之前保存的有效记录，核对账号、有效期、房间及本局开局内容。无凭据不凭空生成，不采信未完成的接管。身份错误、快照校验失败及正常结算的处理不变。
- [等待画面](../../client/src/main.rs#L5928)说明可按 Esc 返回菜单，若出现归队提示则按 Y。玩家仍需主动归队。房主核验身份并发送当前快照，其他玩家无需等候。
- [新增回归](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L556)覆盖房主仍在、截止前保持等待、截止时从已执行帧结束片段、拒绝按完整结算验证。保留已有的归队记录身份、同房不同局、过期和损坏校验。

**三机对照。** 正式版功能集，AppID 908660，A 为房主，C 为槽位 1，B 为槽位 2。仅在[隔离副本](../../target/room-long-stall-v120-20261230/post-fixture/fixture.patch)中让 C 在执行完第 120 帧后停顿 5 秒。商店 58 秒，第 3660 帧开始战斗。两版使用相同的停顿与观测代码，两条修复后路径同一 EXE。对局各用自己的随机种子，逐帧比较仅在同一局内进行。

| 场景 | 房主首个未发帧 | C 回菜单时有效归队文件数 | 按 Y 后 C 从哪帧继续 | C 的购买和学习 | 结果 |
|---|---:|---:|---|---|---|
| 修复前等到超时 | 307 | 0 | 无提示，无法归队 | 无 | A、B 结算，C 录像止于 306，缺少片段结束标记 |
| 修复后等到超时 | 307 | 1 | 2296 | 2483 买鞋、2529 学习 S008 | 三人结算，C 执行 2817 帧 |
| 修复后等待时按 Esc | 308 | 1 | 981 | 1172 买鞋、1223 学习 S008 | 三人结算，C 执行 4133 帧 |

- 前两轮 C 日志从进入交接等待至超时均约 25.001 秒，第三轮到手动返回约 1.452 秒。只比较 C 本机日志时间。三局 A、B 均连续执行 0–4805。归队两局的快照校验值分别为 `58836eb7258a2f5c`、`fc68255fc1d6afb7`，房主发出和 C 安装一致。A 记录 C 重新在线的帧号与快照下一帧吻合。缺席的 1989、673 帧未计入 C 的执行帧数。
- 同局各端实际执行的重叠帧输入及世界哈希逐帧一致，两次归队的购买及学习各成功一次，结算金币按槽位均为 35、16、35。修复后两轮的 8 份录像按各自类型全部通过校验，包含两份回菜单片段。修复前 C 的未封口录像按预期校验失败，A、B 的完整录像通过。九个真实游戏进程退出码均为 0。修复前有三条 IPC 断言及一条 Steam 线程等待警告，未作为归队失败原因。
- [全量回归](../../target/room-long-stall-v120-20261230/full-check.log)工作区 816 通过、37 忽略，Steam 正式版和 Demo 各 401 通过、3 忽略。三组构建与 Clippy 通过，增量缓存硬链接不可用时由 Cargo 改为复制。
- 局限为三机 Steam GUI 中模拟 C 主循环停顿，实际未断网。没有验证真实网络分区、掉线跨过商店截止或原房主同时离线，也未用 Demo 联机。未增加自动恢复。
- [三轮日志索引和录像核对](../../target/room-long-stall-v120-20261230/all-runs.json) · [本轮差异](../../target/room-long-stall-v120-20261230/this-round.patch) · [完整性清单](../../target/room-long-stall-v120-20261230/SHA256SUMS)。附件位于本机 target，原始证据及运行目录均保留。

## 2026-12-30 · 商店买完离场，开战后归队施放陨石

**两轮跨阶段归队均完成。另有一次开局前查房超时。** 分支 codex/v120-stability，HEAD e7be090，基于包含前次修复的工作树。本轮仓库仅增加测试、调整测试辅助函数和文档，未修改生产逻辑。三台 Windows 机器真实 Steam GUI，AppID 908660，协议 119，A 房主，C 槽位 1，B 槽位 2。自动键鼠操作，本次未测音频。

| 顺序和构建 | C 买鞋 / 学陨石 | 首个缺席帧 | 战斗首帧 | 快照下一帧 | 施法 / 延时爆炸对象消失 | 结算帧 |
|---|---|---:|---:|---:|---:|---:|
| 1 常规构建，商店主动退出 | 284 / 335 | 586 | 1140 | 1402 | 1612 / 1693 | 2525 |
| 2 停顿副本，B 入房前查房超时 | 未开局 | — | — | — | — | — |
| 3 停顿及计时副本，超时回菜单 | 234 / 285 | 787 | 2580 | 3001 | 3225 / 3306 | 3965 |

- 第一轮 C 按 Esc 选择离场，A 确认收到 Leave。第三轮仅在[隔离副本](../../target/room-cross-phase-v120-20261230/timed-fixture/fixture.patch)让 C 执行完第 600 帧后停顿 5 秒，C 等待恢复约 25 秒后回菜单。两轮 C 均等 A 进入战斗才按一次 Y。两轮商店时间分别为 16、40 秒，种子不同，未跨局比较哈希或延迟。
- 每局 [归队快照](../../client/src/steam/timeline/opening/gui/returning.rs#L927)在 A 和 C 上的校验值相同，依次为 `3cdcee6dd1f3e80b`、`4db64fae5e0ce4ee`。第三轮 C 的磁盘记录下一帧为 596，离场前实际执行到 786，由房主快照接续至 3001。C 分别执行 1710 和 1752 帧，未计入中间缺席的 816 和 2214 帧。A、B 分别完整执行 2526 和 3966 帧。同局实际执行帧的输入及 World 哈希一致，结算帧、金币、得分、名次一致。
- 每轮四份录像用各自原始构建校验通过，含 C 回菜单片段和归队录像。不同构建直接校验时正常拒绝。补充的[离线读取测试](../../target/room-cross-phase-v120-20261230/inspect-fixture/inspect.patch)从对应原始 EXE 计算指纹，使用[回放观测代码](../../target/room-cross-phase-v120-20261230/inspect-fixture/replay-probe.patch)检查技能和角色。每局从 25 金扣至 6 金，商店截止时应用速度之靴，归队后移速加成 20、E 键绑定一级陨石。单次 E 加左键产生一条权威施法命令，陨石进入冷却，产生一个属于槽位 1 的 DelayedBlast 对象。未断言命中其他玩家。结算金币均为 [35, 16, 35]。
- [新增 Rust 回归](../../client/src/steam/timeline/opening/gui/returning.rs#L380)使用旧于购买的本地记录。恢复后同一轮收包依次送入迟到的升级请求和第一发陨石，确认未升级、未扣款、首发成功且双方状态相同。这种包序是离线构造，三机对局只观察到每笔购买一次。

**入房超时单列。** [第二轮 B 日志](../../target/room-cross-phase-v120-20261230/stalled/test-v119-cross-shop-battle-stalled-20261229T213334-8804963-1/B/stderr.log)先显示 `cannot verify lobby ... reply=None`，返回菜单后才看到同一房间的 LobbyDataUpdate 成功。A、C 已入房，B 未记录成功入房。三端均未开局，停顿注入及归队均未执行。三轮九个游戏进程退出码均为 0。

- [按房号查询](../../client/src/main.rs#L858)受理后开始本地计时，[入房检查](../../client/src/main.rs#L10990)先取已分派的结果，未取得且满 5 秒时取消。此时还没有 JoinLobby。等待期间 [update](../../client/src/main.rs#L7596) 分发回调后会处理首次云设置同步，随后走连接中分支并提前返回，未进入下方菜单探活。第二轮没有精确计时，无法判定等待发生在远端响应、本机初始化或回调分派。没有证据证明 B 的配置有问题。
- [Steamworks RequestLobbyData](https://partner.steamgames.com/doc/api/ISteamMatchmaking#RequestLobbyData) 说明受理请求与回调是两步。文档中的 20 秒上限属于 RequestLobbyList。保留游戏当前的检查和 5 秒期限，不允许迟到回调自行入房。第三轮仅加[计时](../../target/room-cross-phase-v120-20261230/timed-fixture/timing.patch)，B 首次轮询在请求后 103.375 ms，读取成功结果耗时 352.858 ms，C 初次及归队分别为 303.666、230.535 ms。该次成功不解释此前超时。
- [全量检查](../../target/room-cross-phase-v120-20261230/full-check.log)工作区 816 通过、37 忽略，正式版和 Demo 各 402 通过、3 忽略。三组 Clippy 通过。Cargo 增量缓存硬链接失败后回退为复制。没有真实断网、Demo 联机或房主同时迁移测试。
- [三轮证据](../../target/room-cross-phase-v120-20261230/all-runs.json) · [本轮差异](../../target/room-cross-phase-v120-20261230/this-round.patch) · [完整性清单](../../target/room-cross-phase-v120-20261230/SHA256SUMS)。附件位于本机 target。

## 2026-12-30 · 商店只剩一人，接管后跨阶段归队

两轮真实 Steam GUI 对局均通过迁移、归队、施法和结算检查。第一轮整体通过，第二轮 B 关闭游戏时退出码 1，整体失败。原控制器界面流程的 PASS 仅覆盖返回菜单之前的检查。

- 正式版调试构建，AppID 908660，协议 119，三端 EXE、DLL 一致。A 为原房主（槽 0），C（槽 1）购买鞋子、学习陨石后从商店主动离场。A 收到 Leave 后也主动离场，仅剩 B（槽 2）。商店 28 秒，过渡 3 秒，第 1860 帧开始战斗。C 等 B 进入战斗才从菜单归队。第二轮 A 又在 C 施法后归队。
- B 收到 Leave 时 Steam 仍显示 A 为所有者。[迁移检查](../../client/src/steam/timeline/opening/gui/migration.rs#L296)等到所有者变为 B 且 A 离开，[接管](../../client/src/steam/timeline/opening/recovery/loss.rs#L247)先消费连续的缓存帧。两轮接管的下一帧均与 A 离场游标相同。[归队](../../client/src/steam/timeline/opening/gui/returning.rs#L927)时实际 Lobby owner 和提供恢复快照的玩家都是 B。原房主回来后按自己的槽位继续游戏，未夺回房主权限。

| 轮次 | C 两笔成功订单 seq | B 等待帧 + 已缓存帧 → 接管下一帧 | 归队快照下一帧 | 结算 seq / World 哈希 | A/B/C 退出码 |
| --- | --- | --- | --- | --- | --- |
| 仅 C 回来 | 369、420 | 1032 + 4 → 1036 | C 2088 | 3245 / `328082e0c4a2af29` | 0/0/0 |
| C、A 依次回来 | 303、354 | 1072 + 5 → 1077 | C 2136、A 2398 | 3245 / `d880724d7a4b2e6b` | 0/1/0 |

- 同局归队快照的收发校验值一致，第一轮 C 为 `ff73f62fcaf3fa97`，第二轮 C、A 分别为 `fb7944aa2c5edccd`、`19ee9f961901323c`。九份录像含主动离场片段均通过原构建回放校验。同局共同时段的输入与 World 哈希逐帧一致，离场缺席的帧不计作本地执行。[离线补查](../../target/room-migration-cross-v120-20261230/offline-verifier.patch)还在回放中逐帧核对含玩家档案的恢复状态。两局都保留了 C 的消费，结算金币为 35、16、35。两局种子不同，不跨局比较哈希。
- [首次检查](../../target/room-migration-cross-v120-20261230/handoff/audit-initial.log)要求一次点击只出现一帧施法意图，实测不成立。每局 C 都只点了一次，但同一目标的 S008 出现在 2285、2289 和另一局的 2305、2309。[输入采样](../../client/src/main.rs#L1941)会保留普通技能意图，直到本地观察到起手或控制状态。[第一轮](../../target/room-migration-cross-v120-20261230/handoff/timers.log)和[第二轮](../../target/room-migration-cross-v120-20261230/both/timers.log)的冷却都只启动一次，陨石各生成一次，分别在 2366、2386 帧消失。保留 `single_intent_frame=false`，按实际效果判断是否重复施法，未验证命中伤害或其他技能。
- **第二轮退出异常**。三端均已结算、回菜单并交还 Transport。[B 的 Worker](../../target/room-migration-cross-v120-20261230/both/test-v119-handoff-cross-phase-both-20261230T021855-b3ea9ef-1/B/worker.jsonl)于 UTC 02:21:16.874 向 PID 16292 正常请求关闭窗口，02:21:17.639 采集到退出码 1。无看门狗超时或强杀记录。未见 Rust panic，[B 的 Windows Application 日志](../../target/room-migration-cross-v120-20261230/both/test-v119-handoff-cross-phase-both-20261230T021855-b3ea9ef-1/B/exit-events.json)在查询窗口内无匹配的 1000、1001、1002、1026 事件。缺少原生调用栈和析构边界，原因未知。
- 新增[离线回归](../../client/src/steam/timeline/opening/gui/returning.rs#L318)，让唯一接管者积压含两笔消费的四帧，验证接管后的完整状态、在线名单、跨阶段按原槽归队及装备技能。[全量检查](../../target/room-migration-cross-v120-20261230/full-check.log)工作区 816 通过、37 忽略，正式版和 Demo 各 403 通过、3 忽略。三组 Clippy 通过。本轮未改生产代码，未测试原房主突然断网或权威帧缺口。
- [两轮汇总](../../target/room-migration-cross-v120-20261230/summary.json) · [本轮差异](../../target/room-migration-cross-v120-20261230/this-round.patch) · [完整性清单](../../target/room-migration-cross-v120-20261230/SHA256SUMS)。附件位于本机 target。

## 2026-12-30 · 原房主进程突然退出，重启后验证当前房主

[普通构建实测](../../target/room-host-loss-cross-v120-20261230/summary.json)通过，使用上一节同一份正式版调试包。C 商店买鞋、学习陨石，离场游标 528。专用脚本核实进程路径、PID 和窗口后中断本轮 A 的游戏子进程，首个进程退出码 −1 属于预定注入。未关闭 Steam，未模拟仍在运行的断网房主。

- A 日志最后一帧 987，B 在没有收到 Leave 时核实前房主已离厅、Steam owner 已变成自己，下一帧 988，待处理帧 0。B 的第 987 帧和第 988 帧日志相隔 2999 ms，包含本机等待和接管时间。未观察到尾帧丢失。
- C 战斗期从 2154 恢复。一次施法点击留下 2337、2341、2346 三帧意图，冷却只启动一次，陨石只生成一次。A 新进程读取本地归队记录的下一帧为 602，收到 B 的快照后从 2554 继续，保留 0 号槽。两人归队的 Lobby owner 和 recovery_host 均为 B。A、B、C 实际执行 1680、3246、1620 帧，共同时段输入和 World 哈希一致。结算帧 3245，World 哈希 `c9f375f756f7edcc`，三个最终进程退出码均为 0。
- [回放校验](../../target/room-host-loss-cross-v120-20261230/loss-both/offline-check.log)有四份正常录像和一份中断录像。A 的首段缺尾标记，严格校验拒绝，完整记录只到 960。第 961–987 帧用 A 日志对照 B 的日志和连续录像，不给 A 补写尾帧。

### 最后一次购买在两端不一致

- [修复前离线复现](../../target/room-host-loss-cross-v120-20261230/boundary-tick.log)使用 5 秒商店，第 299 帧购买，A 将截止结果写入归队记录，B 缺这一帧便接管。A 以游标 300 归队，B 的首份回复已到 500。两端同轮锁定档案不一致，A 合理拒绝快照，但原流程把拒绝当成仍未收到回复。按 60 Hz 继续推进，缓存第 513 帧时触发[容量保护](../../net/src/lockstep.rs#L2109)，表面报 Transport。收到购买帧、没有购买、只保存截止前记录三个对照均能归队。
- [快照校验](../../client/src/steam/timeline/opening/recovery.rs#L209)区分同轮玩家档案冲突与一般无效回复。[归队](../../client/src/steam/timeline/opening/gui/returning.rs#L774)仍要求当前房主、同一开局、正确槽位、配对 Snapshot 与 Resync。只在房主已变更且出现明确冲突时[返回菜单并保留归队记录](../../client/src/steam/timeline/opening/gui/returning.rs#L977)。普通归队不取得在线迁移的回退权。未更改网络协议、缓存上限或快照发送频率。
- [四组对照与跨轮恢复](../../client/src/steam/timeline/opening/gui/returning.rs#L551)使用真实磁盘格式、锁步和岩浆结算。测试初版在紧邻的下一轮只等一次回复，仍处在原有限速期，改为逐帧驱动双方收发。[纠正回复检查](../../client/src/steam/timeline/opening/gui/returning.rs#L654)覆盖同房主后续纠正、缺失对应 Resync 与相同游标冲突。[原防回退测试](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L348)继续核对历史和游标不变，同时要求返回精确错误。

### 三机复核 · 第一轮拒绝冲突，第二轮从菜单手动归队

[隔离副本对照](../../target/room-host-loss-cross-v120-20261230/cutoff-summary.json)通过。AppID 908660，协议 119，三端同一专用构建。[注入差异](../../target/room-host-loss-cross-v120-20261230/fixture.patch)仅用于本机 target 下的测试副本。没有改变实际工作区的发帧逻辑。

1. C 已购买并离场。[原房主 A](../../target/room-host-loss-cross-v120-20261230/cutoff/test-v119-cutoff-20261230T030001-4b0b88c-1/A/stderr.log#L1990)在第 1679 帧收到脚本合成的本地买鞋操作，在发给 B 前拦截这一次广播。A 本地金币降至 20，写完截止记录后按预设退出 77。该帧没有交给 Steam，不能作为网络丢包证据。
2. [B 接管](../../target/room-host-loss-cross-v120-20261230/cutoff/test-v119-cutoff-20261230T030001-4b0b88c-1/B/stderr.log#L1874)从 1679 重新出帧，A 的金币仍为 25。两条历史在这一个序号有意分叉。[A 重启](../../target/room-host-loss-cross-v120-20261230/cutoff/test-v119-cutoff-20261230T030001-4b0b88c-1/A/stderr2.log#L33)后首次按 Y，在首轮战斗中明确检测到冲突，返回菜单。C 在 2463 恢复。B、C 正常推进到第一轮结算 3245。
3. A 在第二轮商店再次按 Y，从 B 提供的 3431 恢复到槽 0，快照校验值 `c6f7a58f9317a24a`，金币为 35、16、35。A 未补扣那 5 金，也没有带回本机的购买。三端共同执行时段逐帧比对通过，最终结算 6611，World 哈希 `6f48bf0d5315f697`。三端最终退出码 0，无看门狗。四份正常录像通过，A 的首段记录到第 1679 帧但缺尾标记，按不完整处理。验证了冲突处理分支和手动重入，未人工目测提示排版。
4. 同轮档案冲突仍不允许直接覆盖。归队需要房间仍在、记录有效、后续快照满足核对条件。若已是最后一轮，不承诺能再参与当前对局。此次没有放宽任何回退条件，也没有自动把玩家接回游戏。

[全量检查](../../target/room-host-loss-cross-v120-20261230/full-check.log)工作区 816 通过、37 忽略，正式版与 Demo 各 405 通过、3 忽略。三组 Clippy 通过。[本轮差异](../../target/room-host-loss-cross-v120-20261230/this-round.patch) · [完整性清单](../../target/room-host-loss-cross-v120-20261230/SHA256SUMS)。附件位于本机 target。

## 2026-12-30 · v120 原玩家在同一轮归队

本节取代上节关于“同轮档案冲突需要等下轮”的处理建议，保留 v119 原始反例。玩家离开后，只有仍在对局的现任房主能提供当前进度。最后一次购买如果没有到达接管者，归队后不会补买，也不会再扣一次金币。

- [本地记录](../../client/src/steam/timeline/opening/gui/returning/checkpoint.rs#L17)使用 CBRJ2，保留开局记录 CBO2（房号、对局号、种子、固定名单及规则）、账号、版本、上任房主、时间、房名和展示用轮数。内存和磁盘均不再保留用于归队的旧 World、Meta、装备、进度或上一帧。文件校验只检测损坏。按 Y 或正常加入仍须通过[原玩家准入检查](../../client/src/main.rs#L10972)，无票、过期、错账号、错版本或新开一局不能借此取得原角色。
- [请求](../../client/src/steam/timeline/opening/gui/returning.rs#L723)核对本机身份、当前房主、成员和原始槽位，每次手动归队生成独立请求号。房主还没完成接管或上次回复仍在限速期时，等待期间可按原时限每秒最多补问一次，沿用本次请求号。[房主](../../net/src/lockstep.rs#L1616)检查真实发送人、原槽位及对局号，用已应用的当前状态回答，不接受回传的玩家进度。请求和响应使用[新消息 27、28](../../net/src/proto.rs#L71)。统一帧正式版及 Demo 同步升至协议 120，不能和 119 混房或跨版本归队。
- [接收分派](../../net/src/lockstep.rs#L2123)只匹配绑定房主、本次请求和原槽位。单包同时携带快照及接续帧，丢弃其前的旧流量。[核验快照](../../client/src/steam/timeline/opening/recovery.rs#L176)使用不可变开局记录构造初始校验基准，检查内外帧号、开局字节、种子、人数、阶段和规范编码，再[提交游标](../../net/src/lockstep.rs#L2480)并保留随后收到的连续帧。玩家在等待时仍须处于原房间，房主不能变为自己。仍在线的玩家继续遵守原接管及回退约束，[同轮购买保护测试](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L348)仍通过。
- [离线回归](../../client/src/steam/timeline/opening/gui/returning.rs#L548)覆盖截止帧送达、未送达、房主落后一帧、原房主重启、当轮和下一轮归队、同一帧两次请求、过期回复。[网络测试](../../net/src/lockstep/dispatch_tests.rs#L50)覆盖错误身份、错局、错槽、旧快照、新回复前积压 500 帧、回复后的首帧、重复回复及报文长度。

### 三机 Steam GUI 对照，AppID 908660，一次运行

[隔离测试补丁](../../target/room-return-ticket-v120-20261230/fixture.patch)只在 A 第一次启动时模拟最后一帧未送达。[控制记录](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/controller.jsonl)和[独立复核](../../target/room-return-ticket-v120-20261230/cutoff-summary.json)分开保存。此次未使用发布包，三机使用相同的 v120 测试副本。EXE SHA-256 为 `0A72574E4A38ED618812729EB1CDE2770CC29882B20A00977B21481F39B8C864`。

1. C 在 312、364 帧买鞋并学习 S008，下一帧为 553 时离开。[A 在第 1679 帧](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/A/stderr.log#L1996)本地买鞋成功，金币 25 → 20。脚本仅对 B 拦截这一次发送，未调用 Steam SDK，保存记录后按预期退出 77。[B 接管](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/B/stderr.log#L1870)后重出第 1679 帧，A 仍有 25 金币。该帧的输入和 World 不同是预设条件，不能算作 Steam 丢包。
2. A 的[归队文件](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/A/last.bin)为 180 字节，此前相同场景为 6967 字节。[A 重启](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/A/stderr2.log#L26)后第一次按 Y，首轮战斗即回到槽 0，接续帧 2194。[C](../../target/room-return-ticket-v120-20261230/cutoff/test-v120-cutoff-20261230T080116-2581663-1/C/stderr.log#L720)回到槽 1，接续帧 2484。B 仍为房主。两人恢复时快照均与 B 匹配，按槽位的金币均为 25、6、25。A 和 C 各发起一次归队，等待期间分别补问 3 次和 1 次，B 各生成一次快照。各自请求至恢复日志相隔约 3.51 秒、1.23 秒，包含本地处理耗时。
3. 以 B 的 0–6611 全程记录为准，除上述故意分叉的一帧外，两名玩家实际执行的每帧输入和 World 哈希均与 B 一致。三人重新同时在场的 2484–6611 共 4128 帧。两轮分别于 3245、6611 结算，三端排名和比分相同，最终 World 哈希 `9d3e2215972143e1`。四份有正常结束标记的录像或分段均通过验证，A 中断前的一段记录至 1679，按预期报告缺少结束标记。三个最终进程退出码均为 0，无看门狗终止。
4. [全量检查](../../target/room-return-ticket-v120-20261230/full-check.log)工作区 819 通过、37 忽略，正式版和 Demo 各 405 通过、3 忽略，三组 Clippy 均通过。[本轮差异](../../target/room-return-ticket-v120-20261230/this-round.patch)和[校验清单](../../target/room-return-ticket-v120-20261230/SHA256SUMS)存于本机 target。此轮未验证真实断网、归队期间再次换房主或丢失全部本地记录后的恢复。

## v120 归队等待期间再次换房主（2026-12-30）

### 三机复现与原因

A 正常离场时，C 在等归队快照，B 仍有完整进度。Steam 可能把大厅交给刚加入的人，[GetLobbyOwner 文档](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner)明确提醒了这一点。[SetLobbyOwner](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SetLobbyOwner)只允许当前所有者向同一大厅成员移交。两个接口都不能说明某人已经安装了本局快照。

[第一轮失败](../../target/room-return-switch-fixed-v120-20261230/first-failure.json)使用已支持等待中改投新房主、尚未处理「Steam 将 C 选为房主」的中间版本。隔离副本只在 A 仍是房主时让 C 暂缓读取第一次归队回复，最多 16 秒。Steam 回调仍正常运行，未指定接班人，未丢包。三端进程都正常退出，但对局交接失败。

- [C](../../target/room-return-switch-v120-20261230/switch/test-v120-return-switch-20261230T090413-018921f-1/C/stderr.log#L699) 已执行 558 帧后回菜单，按一次 Y，尚未安装新进度。[A](../../target/room-return-switch-v120-20261230/switch/test-v120-return-switch-20261230T090413-018921f-1/A/stderr.log#L1098) 发送了 next=886 的回复，next=1136 主动退出。C 被选为大厅所有者，因无进度拒绝自举并离开。
- [B](../../target/room-return-switch-v120-20261230/switch/test-v120-return-switch-20261230T090413-018921f-1/B/stderr.log#L1265) 的 next=1130，另有 6 帧待执行。B 收到 A 的 Leave 后在本机观察到 C 成为所有者。旧 `Follow::begin` 直接调用 [retarget_host](../../net/src/lockstep.rs#L2293) 清空队列，尚未收到 C 的接管提案。311 ms 后 B 记录 InvalidRecovery，退回菜单。控制器随后才因等不到接管而报错。A、B、C 共同执行的帧内容一致。
- [离线反例](../../target/room-return-switch-v120-20261230/before-owner-yield.log)在确认临时所有者后的第一轮轮询就抓到错误换绑。另一个[先失败的用例](../../target/room-return-switch-v120-20261230/before.log)覆盖旧房主已回包但尚未安装时换房主。

### 两种进度分别处理

1. 已经在对局中的玩家保留原权威的待执行帧、快照和暂停状态。[Follow](../../client/src/steam/timeline/opening/recovery/loss.rs#L361) 收到经 Steam 所有者、发送者、原始名单及基线校验的 Takeover 后才切换 peer 并请求快照。之前若原房主已离开、所有权再次变化，[迁移流程](../../client/src/steam/timeline/opening/gui/migration.rs#L89)重走原选举，沿用原超时。确认提案后不允许绕过 Snapshot + Resync 重开旧选举。
2. 归队者只保留开局凭据，不用旧 World 接管。[等待期间](../../client/src/steam/timeline/opening/gui/returning.rs#L929)若 Steam 把大厅交给自己，原房主已不在且只有一名其他原参赛者在场，则只向该人提交一次移交。须再读取 Steam 所有者，校验原房间、账号、名单和槽位，用新请求 ID 获取该房主的进度。新旧房主同时在场时等待，不采用旧回复。25 秒从首次归队开始计算，换房主不重置。无法安全选择或移交失败时退出本次握手，保留凭据供手动重试。
3. [迁移回归](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L510)覆盖 C 留在房内或退出时 B 均能消化最后 6 帧，已接受接管的分支则不复用旧选举。[归队回归](../../client/src/steam/timeline/opening/gui/returning.rs#L651)覆盖旧回复在途或已缓存、相同帧号、更换请求 ID、移交拒绝、访客、房间和账号不符、连续离场后未结订单不重放。

### 同一操作复测，真实 Steam GUI，AppID 908660

[隔离副本差异](../../target/room-return-switch-fixed-v120-20261230/fixture.patch)仍只延迟 C 读取回复。复测前三台均空闲，使用相同 EXE（`0737C98C9E83CC65EE669F462B41DC764FF5840BAA0BA05F5266BD455887740E`）和 DLL。第一次同名构建复用了旧产物，部署前已排除，实际以独立目标 `probe_return_yield` 编译。正式源码未加入测试用延时或指定接班人的脚本。

- [C 的操作](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/C/stderr.log#L477)在 381、431 帧买鞋、学 S008，next=622 离场。按一次 Y 后，[A 回包](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/A/stderr.log#L1187)的 next=961，A 退出时 next=1233。[C 被 Steam 选中](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/C/stderr.log#L796)后只移交大厅一次。C 在本次等待第 5.133 秒核对到 B 成为房主，换请求 ID，使用 B 的 next=1337 快照，没装入 A 的旧回复。
- [B 观察到 A → C → B](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/B/stderr.log#L1375)。切换前仍保留 next=1228 和 5 帧，消费到 1232 后以 next=1233 接管。日志中的 `successor verified` 只说明 Steam 选出了候选者。B 的 [stderr](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/B/stderr.log#L1410) 在 1246 和 1247 帧之间记录一次 `!IsLocked()`，没有观察到后续帧缺失或退出异常，原因未定。
- [A 在过渡期](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/A/stderr.log#L1521)从 1713 归队。C 在战斗期 next=2111 再次退出，[从 2548 恢复](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/C/stderr.log#L1740)，三次快照都与 B 发出的摘要匹配，金币均为 `[25, 6, 25]`。买鞋和学习各执行一次。
- [控制器](../../target/room-return-switch-fixed-v120-20261230/switch/test-v120-return-switch-20261230T091445-aa73457-1/controller.jsonl)与[逐帧、录像独立核对](../../target/room-return-switch-fixed-v120-20261230/switch-summary.json)均通过。B 连续执行 0–6611，A 共 6132 帧，C 共 5460 帧，各自实际执行的输入和 World 哈希逐帧与 B 一致。最后三人共同的 4064 帧连续，两轮结算帧 3245、6611 的排名、分数和世界哈希一致，六份录像或分段校验通过。三个进程退出码均为 0，无看门狗，无残留归队文件。
- [全量检查](../../target/room-return-switch-fixed-v120-20261230/full-check-yield.log)工作区 819 通过、37 忽略，Steam 正式版和 Demo 各 412 通过、3 忽略，构建和三组 Clippy 通过。[本轮源码差异](../../target/room-return-switch-fixed-v120-20261230/this-round.patch)、[失败现场校验清单](../../target/room-return-switch-v120-20261230/SHA256SUMS)、[复测校验清单](../../target/room-return-switch-fixed-v120-20261230/SHA256SUMS)在本机 target。

仅覆盖三人主动离场和一次真实的临时房主交接。没有模拟真实断网，未验证多个归队者同时竞争、四人以上存在多个候选、无人保存对局进度，或已经接受 Takeover 后再次失去房主。没有更改协议、正式房主离场策略或平台配置。

## v120 并发归队与交接中断（2026-12-30）

### 两个归队者并发请求

[三机 Steam GUI 操作记录](../../target/room-parallel-return-v120-20261230/parallel/test-v120-parallel-return-20261230T125542-64cc1e9-1/controller.jsonl)与[独立核对](../../target/room-parallel-return-v120-20261230/summary.json)。AppID 908660，正式版功能组合，工作区调试 EXE `9055C0B2A62F156224EB6387051E410D8962162231F28B4404E5A354B1980398`。本轮在下述交接中断改动之前构建，没有插入延时。下文的 next 均为下一帧序号。

- A 为槽 0，C 槽 1 买鞋并学习 S008，B 槽 2 只买鞋。C、B 分别在 next=647、684 离场，两个 Y 并发下发。[A 分别发送](../../target/room-parallel-return-v120-20261230/parallel/test-v120-parallel-return-20261230T125542-64cc1e9-1/A/stderr.log#L1388) next=1140、1148，B、C 在商店恢复。随后 C 在战斗期 next=2322 离开，A 在 next=2683 离开，[B 接管](../../target/room-parallel-return-v120-20261230/parallel/test-v120-parallel-return-20261230T125542-64cc1e9-1/B/stderr.log#L2509)时同为 next=2683。A、C 同时请求，分别在 3029、3099 恢复。
- 四个请求 ID 不同，每次快照摘要都与当时房主的记录匹配。四份档案的金币均按槽位为 `[25,6,20]`。A、B、C 实际消费 6266、6156、5334 帧。以 2683 为界拼接两任房主的实际提交序列，0–6611 连续，所有在线片段的输入和 World 哈希逐帧匹配。三个账号最后共同执行 3513 帧，3245、6611 的两轮排名、比分和 World 一致，终帧哈希 `88023bc8e51bc969`。7 份录像或分段校验通过。退出码均为 0，均无看门狗触发，收尾仍有原有 IPC 断言，未见影响对局。
- 并发下发按键不能保证房主在一次收包中收到两个请求。[离线回归](../../client/src/steam/timeline/opening/gui/returning.rs#L788)在一次 `Running::serve` 前排入两个请求，让另一人的回复先出现，交换请求与消费顺序，核对实际槽位、快照和归队后第一条新购物命令。该人为交错只用于离线测试。

### 第二任房主在快照安装前离开

[原机制](../../client/src/steam/timeline/opening/gui.rs#L267)把房主交接校验失败视为本局结束，清除归队凭据。跟随者已经验证 Takeover 并切换 peer、正在等 Snapshot 和 Resync 时，若对方离开，仍然不能安装旧快照或回到原选举。但是其他人可能还在继续比赛。

[现在](../../client/src/steam/timeline/opening/recovery/loss.rs#L360)先确认在等待快照、peer 为已核对的接任者、本机账号与本局大厅一致且自己仍在场。若该 peer 已不是可确认的所有者或已经不在成员列表，[封存最后实际执行的录像片段](../../client/src/steam/timeline/opening/gui/migration.rs#L32)，然后[保留凭据回菜单](../../client/src/steam/timeline/opening/gui/migration.rs#L298)。沿用原有迁移中离场路径，仅读最后验证的本局凭据。玩家再次按 Y 仍要重新核实当前房主、身份和本次请求，不能用半套恢复数据接管。未收到提案前的选举、快照内容不合法等拒绝路径保持原样。[回归](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L565)分别模拟无回复和已缓存未安装的回复，两个分支都不应用该快照，录像按菜单片段结束，不算整局结算。

### 连续换房主实机验证

[控制记录](../../target/room-parallel-return-v120-20261230/interrupted/test-v120-snapshot-source-loss-20261230T130221-40065c8-1/controller.jsonl)和[复核结果](../../target/room-parallel-return-v120-20261230/interrupted-summary.json)。第二轮用[隔离副本](../../target/room-parallel-return-v120-20261230/fixture.patch)，三端 EXE `82E23ECCFBA281E3496B6B34CDCA61F8D063E46484EFFE83BA3B788CAFFA4E60`。只在跟随者接受 Takeover 并请求快照后延后读取，直到房主变化或本次迁移满 21 秒。保留原 25 秒超时、Steam 回调、实际选主、发送与归队行为。没有切断网络或手动指定新房主。[比对](../../target/room-parallel-return-v120-20261230/source-check.json)覆盖 client、net、net-steam 的 77 份 Rust 源文件，除测试等待外一致。

1. [A 离开](../../target/room-parallel-return-v120-20261230/interrupted/test-v120-snapshot-source-loss-20261230T130221-40065c8-1/A/stderr.log#L754)，[C 接管](../../target/room-parallel-return-v120-20261230/interrupted/test-v120-snapshot-source-loss-20261230T130221-40065c8-1/C/stderr.log#L711)，两端 next=570。[B 已切换 peer](../../target/room-parallel-return-v120-20261230/interrupted/test-v120-snapshot-source-loss-20261230T130221-40065c8-1/B/stderr.log#L664)，next=566，等待快照。C 记录 next=643 和 797 两次快照生成。日志无法证明第一份是否已进入 B 的 Steam 接收队列。A 从 797 恢复。
2. C 正常离场时 next=996，A 接任时也为 996。[B 记录](../../target/room-parallel-return-v120-20261230/interrupted/test-v120-snapshot-source-loss-20261230T130221-40065c8-1/B/stderr.log#L689)来源变化，在 565 收尾，ticket=true。大厅仍在，按 Y 后向 A 请求快照，next=1458 回到槽 2。C 在 1459 恢复。B 没有安装 C 的半套恢复数据，没有自行接管，原片段无接管记录。三人金币均为 `[25,6,25]`。
3. [初版复核器](../../target/room-parallel-return-v120-20261230/audit-initial.log)把 C 在重新归队之后的客户端帧也拼进房主序列，触发重复帧检查。[修正](../../target/room-parallel-return-v120-20261230/audit-handoffs.py)使用 A 0–569、C 570–995、A 996–6611 三段权威帧，保留所有客户端帧参与对照。只重新分析同一批文件。三端分别实际执行 6385、5720、6149 帧，末尾 5153 帧三人都在场。两轮结算一致，最终 World 哈希 `5efe7eb6f33d5994`。6 段录像全部可验证。退出码均为 0，无看门狗，A 日志记录一次 Steam 网络服务线程等锁 83 ms，未发现帧缺失。
4. 对两个场景分别做了[录像帧内容比对](../../target/room-parallel-return-v120-20261230/byte-check.json)。每场 6612 个序号，统一还原开局槽位后，比对每个实际录到的输入帧字节及 116 个检查点的哈希。同序号多份记录一致。前一场 802 帧、后一场 689 帧只有一个客户端留有记录，这些帧不计作多端验证。真实断网、无人持有可用进度、四人及以上交接仍未验证。若所有者暂时读不到，也会保守退回菜单，保留手动归队机会。
5. [完整检查](../../target/room-parallel-return-v120-20261230/full-check.log)工作区 819 通过、37 忽略，Steam 正式版和 Demo 各 414 通过、3 忽略，三组构建和 Clippy 通过。[本次增量](../../target/room-parallel-return-v120-20261230/this-round.patch)以开工时未提交的工作区为基线。[本机证据清单](../../target/room-parallel-return-v120-20261230/SHA256SUMS)保存在 target，未发布。
