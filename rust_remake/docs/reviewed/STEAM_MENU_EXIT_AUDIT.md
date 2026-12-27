# 统一帧 GUI 退出与 Steam 大厅异步操作复核

**最新进度**　已修复下文的大厅时序和入房失败处理。三机复现并修复[移交后无法取消准备](#等待房间)及[未满房确认被重复使用](#未满房确认被重复使用)。另一次 PC-A 关窗退出码为 1，原因未确定。上次 C 的异常退出仍未定位。各节行号对应当次构建输入。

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
