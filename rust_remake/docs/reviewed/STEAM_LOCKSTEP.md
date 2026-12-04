# Steam 与锁步验证范围

2026-11-20 整理。以下实测发生于 2026-11-18，AppID 908660，使用各轮报告记录的构建。

| 证据 | 已验证的范围 |
| --- | --- |
| [3A-1 基线](../../tools/STEAM_LOCKSTEP_3A1.md#实测记录) | 三机真实 Steam Lobby/P2P，以正式 HostLockstep 和 ClientLockstep 连续提交或消费 600、3600 帧。各 seq 权威输入逐帧一致且恰好一次，两轮协议和自动化均 PASS。 |
| [3A-2 首次单帧拦截](../../tools/STEAM_LOCKSTEP_3A2.md#四次实际运行全部保留) | C 通过正式 ReqFrame 恢复 seq=200；同轮 B/C 此后均停在 218，整体 FAIL。 |
| [3A-2D 后续独立单帧拦截](../../tools/STEAM_LOCKSTEP_3A2D.md#三轮实际结果) | 测试专用 auth-prewarm 模式下，首发 Frame(200) 只对 C 拦截一次。正式缓存补发成功，三端最终各完成 600 帧，协议和自动化均 PASS。 |
| [正式消息分派与 Host 授权](../../LOCKSTEP_RECEIVE_DISPATCH.md) | 统一接收分派的离线回归可查[配置等待保留 Leave](../../net/src/lockstep.rs#L2544)和[快照等待保留配置](../../net/src/lockstep.rs#L2571)。身份校验另见 [Host 授权报告](../../HOST_AUTHORIZATION.md)。 |

## Steamworks 文档对应的验收证据

| 核对项 | Steamworks 提供的语义 | 项目测试应查的证据 |
| --- | --- | --- |
| 发送与实际应用 | `SendMessageToUser` 可触发隐式建连，SDK 不会发出逐条成功通知。同一对端、同一频道的可靠消息，如果送达，会按发送顺序交付一次。[官方发送接口](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages#SendMessageToUser) | 分开记录 SDK 返回、房主 `HostLockstep` 收到配置、游戏档案应用及三端进战斗前的最终配置。`SteamTransport::send_to` 的 `Ok` 也可能表示进了本地队列。队列满会淘汰最旧消息，传输日志独立标记。 |
| 房主静默与恢复 | `SessionFailed` 是异步回调。对端主动关闭或闲置超时不保证产生回调，`GetSessionConnectionInfo` 可作诊断。[官方会话诊断](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages#GetSessionConnectionInfo) | 用实际房主包、合法 `Leave` 或定向快照来确认游戏恢复，用连接状态辅助解释。游戏自身的静默阈值不表示 Steam 已移交大厅。 |
| 大厅换主 | 旧大厅所有者离开后，Steam 自动将所有者交给同大厅的其他成员，`GetLobbyOwner` 提供当前所有者。[官方大厅所有者接口](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner) | 记录旧房主和新 Lobby Owner 的身份，再核对快照来源、槽位、基线以及首个继续推进的帧。进厅与游戏迁移各自验收。 |

先前的同房主恢复实测已经直接观察到 B 收到 20 金、无装备的快照，恢复后保留 15 金与一级速度之靴，最后三端配置相同。新增离线对照把购买和恢复请求按序交给真实锁步分派，检查房主已收到配置时，仍可能先从现有缓存回复旧快照。实机的旧快照本身无法区分“尚未收到配置”和“已收到但尚未应用”。

本地待发队列每个对端最多保留 1024 条。离线回归用真实协议编码填满生产队列，验证排在最前面的 `PlayerCfg` 和 `ReconnectReq` 都会被后续 `RoomState` 淘汰。保留下来的消息仍按原顺序排队。溢出日志与 SDK 错误分开节流，累计淘汰达到 1、2、4 等次数时记录对端、被淘汰的消息类型和长度。这个对照未调用 Steam API，也没有验证真实 Steam 环境中的积压频率。开战前的最终配置核对和恢复后重报属于游戏层的独立路径。

学习期客户端现在消费本地队列的配置淘汰通知。仅当被淘汰的 `PlayerCfg` 对应当前房主和当前购物轮次，才清除已提交标记并补发当前档案。普通心跳、归队请求及开战配置走原有路径。重新进入大厅清除旧通知。离线同时覆盖无淘汰时保持静默、发生淘汰时重报，以及立即提交失败时保留待发送状态。该机制观测的是游戏自己的待发队列，端到端交付仍由游戏配置核对验证。

三机受控对照 `steam-v108-shop-eviction-probe-steam-20261204T054500-0e27f19-1` 通过。在隔离构建中，仅 B 的一条购物配置被实际本地队列淘汰，1024 条填充消息在进入 SDK 前全部移除。B 的正式学习期路径补发一次，A 在购物截止前已经应用 15 金与一级速度之靴。开战前三端配置一致，退出码均为 0。报告、构建哈希、三端日志和隔离探针差异见 `target/gui-v108-shop-eviction-probe/`。该实验观测了一次游戏队列淘汰后的真实 Steam 补报，尚未测量自然拥塞的发生频率或持续积压下的行为。

## 历史实验索引

下列记录使用各自的实验构建。原始日志、报告、EXE 哈希及审查包保存在各次实验的本地证据目录，源码检出只包含这里的摘要和使用说明。

| 阶段 | 记录 |
| --- | --- |
| 阶段 1 / 1B | [三机 P2P 基线](../../tools/STEAM_PHASE1.md) · [冷启动首包诊断](../../tools/STEAM_PHASE1B.md) |
| 3A-1 / 3A-2 | [权威输入帧](../../tools/STEAM_LOCKSTEP_3A1.md) · [单帧拦截与补帧](../../tools/STEAM_LOCKSTEP_3A2.md) |
| 3A-2B / 3A-2C | [后端与队列诊断](../../tools/STEAM_LOCKSTEP_3A2B.md) · [内部日志及 Relay 观测](../../tools/STEAM_LOCKSTEP_3A2C.md) · [控制时序](../../tools/STEAM_LOCKSTEP_3A2C_APPROVAL_AUDIT.md) |
| 3A-2D / 3A-2E / 3A-2F | [认证预热对照](../../tools/STEAM_LOCKSTEP_3A2D.md) · [仅认证门控](../../tools/STEAM_LOCKSTEP_3A2E.md) · [门控后的退出诊断](../../tools/STEAM_LOCKSTEP_3A2F.md) |

## 终帧补发与其他玩家归队

- **无后继帧时可以补回终帧。** 测试让正式 HostLockstep 生成并缓存终帧，然后让 ClientLockstep 安装终帧前的定向快照。恢复屏障清掉此前已缓存的旧帧，Client 立即请求同 seq，Host 从缓存补回。Host 始终未生成下一帧；客户端只消费一次，重建后的 World 哈希与 Host 一致。[端到端回归](../../net/src/lib.rs#L195) · [恢复屏障](../../net/src/lockstep.rs#L1994)
- **另一名玩家归队时，在线客户端仍消费原始终帧。** Host 给归队者定向回复后，在线客户端保持自己的基线，直接消费原始帧，未发送补帧请求。两边独立模拟的终帧 World 哈希相等。[三端内存传输回归](../../net/src/lib.rs#L253) · [定向回复](../../net/src/lockstep.rs#L1210)

两条回归取代了离线脚本中沿用旧断言的 `BLOCKED` 项。运行期实现未改动。测试使用内存传输与正式锁步 API，实机归队和 GUI 结算仍待单独验收。

## 切局时迟到的终帧

默认 Steam FFA 的 Host 在终帧后停止产帧，Client 消费终帧后保留递增的期望序号。学习期和配置等待共用接收分派，低于期望序号的重复帧不会入队。[客户端三端回归](../../client/src/main.rs#L14299) · [序号下限](../../net/src/lockstep.rs#L1614)

离线对照让 Host 在学习期从真实缓存补发上一局终帧给 B，并在 C 收齐第二局配置后再投递一份相同终帧。两个客户端均未应用旧帧、未发额外补帧请求。Host 生成第二局第一帧后，三端各消费一次，权威输入和 World 序列化状态一致。测试调用正式锁步接口与客户端结算函数，GUI 事件循环和 Steam 实机另行验收。

## 历史第 29 和 30 轮对账

用户提供的《testingLL 完整阶段性审计结论与后续规划》§3、§6 记录的是较早源码和候选补丁，下面只按当前工作区确认行为。

- **N-04 的多扫描器结论已过时。** 当前 Host 使用[统一读包路径](../../net/src/lockstep.rs#L1129)，Client 使用 [`receive_one`](../../net/src/lockstep.rs#L1573) 统一解码、验来源、分派。配置和归队两个误吞回归通过。历史约 15 处直接接收不能用作当前改造范围。
- **N-01、N-02、N-05 中有已验证的窄路径修复。** 现行测试覆盖槽位授权、伪 Leave、未经授权的 Takeover、未解码快照不能推进归队基线。客户端迁移还依据 Steam 大厅 owner，并在安装快照后恢复对局；这组离线测试不能覆盖三机迁移的所有到达顺序。[Host 授权](../../HOST_AUTHORIZATION.md) · [快照入口](../../client/src/steam.rs#L244)
- **旧采购回滚探针与当前客户端测试覆盖不同入口。** 旧 `net` 探针仍可让同帧缓存缺失本地购鞋；正式客户端现已在接管和迁移归队时调用 `preserve_local_learning_config`，其直接测试通过，覆盖同回合、同学习阶段、同帧保留本地购买。后续应用正式 Steam 流程验收跨阶段、跨帧和多人并行购买，旧底层探针不能独自判整条链仍然失败。[旧探针](../../net/src/lockstep.rs#L3257) · [客户端对照](../../client/src/steam.rs#L906)

本轮 `cargo test -q --offline --locked -p net --lib` 为 119 通过、16 忽略。另重跑上述一个旧忽略用例，仍触发原断言；真实客户端的配置合并和 owner 授权两项离线测试通过。未重新执行 Steam。未用候选补丁文件来认定已合入。

## SSH 调度桌面 GUI 启动（2026-11-21）

Windows OpenSSH 的控制进程在 Session 0。此前直接在该会话启动 GUI 曾在 ggez 建窗时遇到 wgpu 的无效纹理错误。历史 GUI Worker 使用 `Interactive` 计划任务切到已登录用户的桌面。现在可用独立的 `steam-gui-startup.ps1` 先验收启动路径，再进行完整对局测试。[直接启动错误](../../target/audio-optional/smoke/ssh-default/stderr.log) · [启动脚本](../../tools/steam-gui-startup.ps1)

在节点上运行以下命令，`-ExePath` 指向包含字体及对应 DLL 的构建包。可由 SSH 运行同一命令。

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\steam-gui-startup.ps1 -ExePath C:\path\to\package\client.exe -NoAudio
```

脚本使用独立目录保存 EXE SHA-256、Worker 与游戏 SessionId、游戏 PID、窗口就绪证据、stdout、stderr 和真实退出码。Worker 拒绝在 Session 0 内启动游戏。默认以单机模式运行，`-NoAudio` 可选。通过条件包括取得窗口句柄、客户端到达事件循环，且在正常关闭后退出码为 0。

同一 v105 EXE 的三机启动检查全部通过。SSH 控制器均在 Session 0，PC-A 的 Worker 和游戏在 Session 2，PC-B、PC-C 在 Session 1。三端均正常关闭且退出码为 0，B/C 日志经 SCP 回收。该实验范围是 GUI 启动及退出。[PC-A](../../target/gui-startup/CircleBrawl-GuiStartup-1335ea2fa77949a0bd54bb2d093c48fb/result.json) · [PC-B](../../target/gui-startup/collected/PC-B/runs/CircleBrawl-GuiStartup-4c7bf7338dd94990bf9fe9fac657d059/result.json) · [PC-C](../../target/gui-startup/collected/PC-C/runs/CircleBrawl-GuiStartup-34ad21fd61ee4a2f91388ece3fd2512d/result.json)

## v105 弹体连携三机对照（2026-11-21）

AppID 908660。使用当前 v105 的正式 `World` 与锁步代码，附加测试专用场景夹具。三台机器均应用 seq 0–599，权威输入与 World 哈希逐帧一致，终帧哈希 `0a6d0cc30ed8be3f`。自动化、协议与 World 校验均通过。三端退出码为 0，无补帧请求和看门狗触发，原始日志与 26 份冻结源码哈希已核验。[锁步报告](../../target/steam-v105-projectile-world/isolated-workspace/target/runs/steam-v105-projectile-world-20261121T133731-c2f35188/report.json) · [World 报告](../../target/steam-v105-projectile-world/isolated-workspace/target/runs/steam-v105-projectile-world-20261121T133731-c2f35188/world-report.json) · [完整性记录](../../target/steam-v105-projectile-world/isolated-workspace/target/runs/steam-v105-projectile-world-20261121T133731-c2f35188/integrity-check.json)

| 帧 | 三端一致结果 |
| --- | --- |
| 75、85 | 帧首剩余寿命为 15 ms 的火球反射后当帧打出 7 点伤害，11 ms 的火球先到期 |
| 95 | 反射火球被另一发火球拦截，爆心 `x ≈ −153`、半径 198.4，伤害归盾主 |
| 110、111 | 搬运弹反射后转归盾主，原施法者到期时移动至 `x ≈ −175` |
| 130、140、150 | 搬运火球、双生弹的一端和滚石均交换位置，双生弹继续配对，滚石半径保持 72，旧位置旁的火球仍存活 |
| 215 | 盾主的 1 级闪电引爆反射后的普通火球，按盾主 5 级的火球基础伤害计算连携，半径中点伤害 8.96 |

同轮复测 v99 的九项场景，合计 18 项逐节点观察通过。盾和闪电由正式权威输入触发，测试夹具安排了弹体初态和角色站位。GUI、自然对局和其他碰撞组合未覆盖。第一次启动因 PC-A Worker 的 Windows PowerShell 未加载 `Get-FileHash` 所在模块，未建立测试大厅。隔离脚本显式加载模块后用同一构建重新执行。三端 stderr 仍各有两行 Steam IPC 诊断，原文保留。[首次控制器错误](../../target/steam-v105-projectile-world/isolated-workspace/target/runs/steam-v105-projectile-world-20261121T133426-ca1217ed/A/worker-error.txt)

## v105 三机 GUI 同进程重开 FFA（2026-11-21）

AppID 908660。三端使用同一 v105 Steam GUI 构建，在各自的交互桌面以 `--no-audio` 运行。第一场完成三轮后，三端按 Q 返回主菜单。房主按菜单日志分步进入创建房间界面，确认人数上限为 3 后提交。两客户端从房间列表加入新大厅，房号与房主一致。三台机器全程各启动一个客户端进程。[GUI 报告](../../target/gui-v105-ffa-reopen/gui-v105-ffa-reopen-20261121T135104-bffdce2-1/gui-report.json) · [控制器时间线](../../target/gui-v105-ffa-reopen/gui-v105-ffa-reopen-20261121T135104-bffdce2-1/controller.jsonl)

| 场次 | 三端一致的终帧 | 最终 World 哈希 | 最终比分 |
| --- | --- | --- | --- |
| 第一场 | 1108、2211、3209 | `da6657ade6ed896f` | 3 / 0 / 0 |
| 第二场 | 1146、2291、3253 | `d1aa6a5d856f96ea` | 3 / 0 / 0 |

两场均从 seq 0 开始。每轮依次完成购物截止、配置校验、战斗和单次结算，三端逐轮的比分、名次、终帧与 World 哈希一致。各节点从购物截止到校验开战的本地间隔为 3.035–3.152 秒。第二场结束后，三端均回到主菜单并正常退出 0，B/C 日志经 SCP 回收，临时任务已清理。自动化通过把 B/C 引到场外触发环境死亡来驱动结算；自然技能交战、断线归队和换主未覆盖。[完整性记录](../../target/gui-v105-ffa-reopen/gui-v105-ffa-reopen-20261121T135104-bffdce2-1/integrity-check.json)

## v99 拆柱三机对照（2026-11-21）

AppID 908660，同一份 v99 冻结源码，三端 EXE/DLL 哈希一致。正式 Steam 锁步应用 seq 0–599，三端权威输入和 World 哈希逐帧一致，终帧哈希 `ef5a7d6bc349ab9e`。seq 575 提前拆柱，后续两弹互撞；seq 585 预设的拆柱弹晚到，先到的一发被柱挡住并拆柱，槽 1 与槽 2 的两弹存活；seq 595 第一次撞柱只扣血，柱仍挡住第二发，仅槽 1 的火球存活。三项均恰好记录一次拆柱。同轮复测 v98 的六项弹体场景。[协议报告](../../target/steam-v99-pillar-recheck/isolated-workspace/target/runs/steam-v99-pillar-recheck-20261121T080906-86da1849/report.json) · [World 报告](../../target/steam-v99-pillar-recheck/isolated-workspace/target/runs/steam-v99-pillar-recheck-20261121T080906-86da1849/world-report.json)

锁步、World 与自动化均 PASS。三端退出码为 0，无补帧请求、无看门狗，结果文件齐全。Steam 退出仍有 IPC 警告，原始文本随包保留。测试夹具安排弹体、柱和角色位置，反射盾由正式权威输入施放。GUI 和自然交战未覆盖。[完整性记录](../../target/steam-v99-pillar-recheck/isolated-workspace/target/runs/steam-v99-pillar-recheck-20261121T080906-86da1849/integrity-check.json)

## v98 碰撞顺序三机对照（2026-11-21）

AppID 908660，三端 EXE/DLL 哈希一致。正式 Steam 锁步和三端独立 World 连续应用 seq 0–599，权威输入与每帧 World 哈希均无分歧，终帧为 `c0d9ceeb6cb32e20`。seq 510 命中以 1600 单位/秒移动的目标，实际伤害 7 且归槽 0。seq 550 火球先互撞，柱保留 40 HP。seq 570 柱先接触后降为 33 HP，另一枚火球保留。seq 60 盾缘反射、seq 240 火球擦碰、seq 420 滚石增长也与 v96 的定向结果一致。[协议报告](../../target/steam-v98-contact-order/isolated-workspace/target/runs/steam-v98-contact-order-20261121T075853-7e093e2e/report.json) · [World 报告](../../target/steam-v98-contact-order/isolated-workspace/target/runs/steam-v98-contact-order-20261121T075853-7e093e2e/world-report.json)

锁步、World 和自动化均 PASS。三端退出码为 0，无看门狗、无补帧请求，结果文件均回收。三个 stderr 仍保留 `Invalid pipe handle specified` 和 `PostConnectionStateMsg failed to read result code`，本轮未复现先前的原生异常退出。场景由测试夹具布置位置和移动，盾由真实权威输入施放，GUI 和自然对局未覆盖。[完整性记录及警告](../../target/steam-v98-contact-order/isolated-workspace/target/runs/steam-v98-contact-order-20261121T075853-7e093e2e/integrity-check.json)

## v96 弹体三机对照（2026-11-21）

AppID 908660，同一份 v96 冻结源码和同哈希 EXE/DLL。三台独立执行正式 World，使用 Steam P2P 及正式锁步完成 seq 0–599，权威输入逐帧一致且恰好应用一次，World 哈希无分歧，终帧为 `fb29489360409ece`。盾缘反射、两枚火球擦碰与滚石同帧增长均有实际逐帧事件，具体数值见[弹体专题](PROJECTILES.md#v96-滚石撞弹与半径增长)。[协议报告](../../target/steam-v96-projectiles/isolated-workspace/target/runs/steam-v96-projectiles-20261121T072835-8cc6041e/report.json) · [World 报告](../../target/steam-v96-projectiles/isolated-workspace/target/runs/steam-v96-projectiles-20261121T072835-8cc6041e/world-report.json)

锁步与 World PASS，整体及收尾 FAIL。A/B/C 进程退出码为 `0/-1073741819/-1073741819`，均无看门狗。B/C 完成全部权威帧后进入 `steam_transport_drop_begin`，后续边界与 `result.json` 缺失。按真实进程 PID 对应的 Windows Application Event 1000 为 B 记录 19405、C 记录 10351，均报告 `steamclient64.dll` 版本 11.23.65.88、`0xC0000005`、偏移 `0xABE1FC`，与此前 v93 GUI 的 B 样本故障地址相同。当前证据未给出原生调用栈及触发原因。[B 事件](../../target/steam-v96-projectiles/isolated-workspace/target/runs/steam-v96-projectiles-20261121T072835-8cc6041e/B/application-events.xml.txt) · [C 事件](../../target/steam-v96-projectiles/isolated-workspace/target/runs/steam-v96-projectiles-20261121T072835-8cc6041e/C/application-events.xml.txt)

## v93 默认 FFA 三机基线（2026-11-21）

同一 v93 EXE/DLL、AppID 908660。第一次运行三端完成三小局，终帧为 1128、2261、3221，逐局比分和名次一致，终场 World 哈希为 `8cb093c62546624e`，比分为 `3/0/0`。三端均退回主菜单。重开时 A 的第二个大厅实际容量为 2，B 加入，C 收到 `LobbyEnter Full`，第二场未开战。控制脚本此后要求实际建房前确认人数上限为 3。第一场的比赛证据和重开失败均保留。[首次报告和原始日志](../../target/gui-v93-ffa-baseline/gui-v93-ffa-20261121T061658-c11758f-1/gui-report.json)

第一次运行的窗口关闭请求后，A/B/C 的真实退出分别为 `1/-1073741819/0`。PC-B 的 Windows Application Event 1000（记录 19386）按进程 PID 和 EXE 路径对应此次测试，记录 `steamclient64.dll` 中的 `0xC0000005`，偏移 `0xABE1FC`。事件证明故障模块和异常类型，调用栈及触发原因仍待确认。A 的退出码 1 原因未知。此异常发生在第二房间等待时的提前收尾阶段。[PC-B Windows 事件](../../target/gui-v93-ffa-baseline/pc-b-application-events.txt)

第二次运行复现三端三小局一致，终帧为 1940、3926、5720，终场 World 哈希为 `d4c1ffe117377f4a`，比分为 `3/0/0`。房主端的设置日志显示脚本进入了不同设置行，实际把基础回血设为 5、首轮配置期设为 5 秒，局间配置保留默认值。这一场仍为轮次 FFA。退回主菜单后，房主未记录人数改为 3，控制器在建房前停止，三端正常退出 0。[第二次报告和原始日志](../../target/gui-v93-ffa-baseline/gui-v93-ffa-20261121T062055-92270f3-1/gui-report.json)

两次完整第一场共 18 个节点级购物过渡，单机日志时间差为 3.053–3.120 秒。由 B/C 主动出界构造预期，程序逐小局校验 A 增加 1 轮胜、B/C 不加分，另比对三端名次和 World 哈希。记录为终帧采样，未逐帧收集全部 World 哈希。

两次缩短重开验证的尝试均未进入正式战斗。第三次首轮使用默认 40 秒购物，控制器等候时限没有覆盖 5 秒准备倒计时、40 秒购物及 3 秒过渡，提前关闭了进程，三端已记录配置截止。第四次增加该时限后，房主未确认脚本选中的总轮数为 1，控制器在准备前退出。两次三端退出码均为 0。键盘操作需要按确实进入的设置页、字段值和建厅人数分步验证。[第三次报告](../../target/gui-v93-ffa-baseline/gui-v93-ffa-20261121T062530-63024f4-1/gui-report.json) · [第四次报告](../../target/gui-v93-ffa-baseline/gui-v93-ffa-20261121T062707-b61c0eb-1/gui-report.json)

## v91 三机 GUI 回归（2026-11-21）

撤回按文本焦点自动切换 IME 的试验后，以 AppID 908660 和同一份 v91 构建，通过 SSH 运行两场三机正式 GUI。每场完成两个 FFA 小局。首轮配置 10 秒，局间配置 5 秒。第二场另验证 B 准备、取消准备、重新准备后正常开局。各小局的结算帧、World 哈希、比分和名次在同场三端一致。配置截止至开战为各端日志上的 3.049–3.119 秒，六个进程均退出 0。此对照通过受控走位触发结算，测试范围为大厅、配置、开战与结算。[第一场](../../target/gui-v91-ssh/gui-v91-ssh-20261121T004402-25d49e7-1/gui-report.json) · [第二场](../../target/gui-v91-ssh/gui-v91-ssh-20261121T004402-25d49e7-2/gui-report.json)

前置失败尝试的原始日志分别保留。一次本机 Worker 无法加载 `Get-FileHash`，另一次 PC-C 的默认 PowerShell 策略拒绝启动脚本。后一尝试中，B 加入已关闭的房间后未自行退出，关闭窗口后仍存活，控制器回收了该次测试 PID，并记录强制终止与真实退出码。正式回归沿用既有的进程级脚本启动参数，Windows 策略保持原值。[失败现场与 B 清理](../../target/gui-v91-ssh/gui-v91-ssh-20261121T004228-6932cbb-1/B/controller-cleanup.json)

## v81 三机对照（2026-11-20）

AppID `908660`，A 为房主、B/C 为客户端。两轮均从相同的本地源码基线构建，各轮分别检验三端 EXE、DLL 和证据文件。

| 运行 ID | 验证范围 | 结果 |
| --- | --- | --- |
| `steam-v81-baseline-20261120T115720-628dc4ce` | 600 帧逐帧比对权威输入 | 三端各 600 帧，整体 PASS，退出码均为 0。 |
| `steam-v81-world-20261120T120312-6c1bcde5` | 无图形夹具以同一随机种子和权威输入驱动三份正式 World | 三端 600 帧输入及 World 哈希一致，最终哈希 `bd5bd834f28a0899`。PC-A 完成对局夹具后在 Transport 释放窗口退出，真实退出码 1，看门狗未触发。协议和 World PASS，整体收尾 FAIL。 |

原始日志保存在本地 `target/steam-v81-acceptance-20261120T115705/`。夹具只产生移动输入。完整 GUI 对局、结算、连续开房以及双生弹交互仍待实机验收。3A 历史结果按各轮的 run ID 回查。

### v81 三机 FFA 与新房首帧

后续实测 `steam-ffa-cycle-20261120T124908-430f1613` 通过同一真实 Steam 大厅的准备、取消准备、重新准备、首次购买、局间升级和两小局结算。三端权威输入与 World 哈希在 seq 0–119 一致。seq 59 进入学习期，seq 119 进入整场结算。最终比分为 `2/0/0`，三端的名次、金币与连杀一致。未重启进程便加入不同 ID 的新房，三端确认其 seq 0 采用本场三个新输入。

夹具调用正式 Transport、Lockstep、World 和从当前客户端提取的结算函数。它加速商店并布置岩浆阵亡和伤害统计。第二场验证到新房首帧。GUI、两场完整自然战斗和实际音画仍待验收。三端认证通过，PC-A 在第二房间结束后的 Transport 释放窗口以退出码 1 结束，B/C 为 0，看门狗均未触发。对局、World、重开首帧 PASS，进程收尾 FAIL。证据保存在本地 `target/steam-v81-ffa-20261120T124743/isolated-workspace/target/ffa-cycle-runs/steam-ffa-cycle-20261120T124908-430f1613/`。

### v81 三机战斗中归队

实测 `steam-v81-recovery-20261120T130656-6c496707`，A 为房主，C 在应用 seq 39 后离开原 Steam 大厅并短暂停止上行。A 以测试夹具设定的空闲阈值在下一待发 seq 74 标记槽 2 掉线，A/B 持续应用 seq 0–239。C 使用原 SteamID 返回同一个大厅，从临时槽进入正式 `rejoin_world_step`，安装基线 seq 120 的快照并恢复至槽 2。快照 World 哈希 `da3ddb8d0b446dbd` 与 A 应用 seq 119 后一致，C 从 seq 120 连续应用到 239。报告对比所有共用 seq 的完整输入条目和 World 哈希，确认归队后 C 的新输入重新进入权威帧。

协议和自动化均 PASS，三端退出码为 0。测试复用同一进程与 Steam 会话，采用受控离房与暂停上行。真实断网、进程重启、GUI 归队和换主未覆盖。证据保存在本地 `target/steam-v81-rejoin-20261120T130424/isolated-workspace/target/recovery-runs/`。同目录保留启动失败 `steam-v81-recovery-20261120T130426-abc3a07b`，该轮使用了共享 Cargo 目标目录里的旧 FFA EXE，在入房前拒绝 `recovery` 参数。有效轮使用独立空构建目录重编译并核验了三端哈希。

### v81 正式 GUI 一整场 FFA

实测 `gui-v81-20261120T131523`，三台 GUI 使用同一 EXE/DLL。同一 Steam 大厅中，B 执行准备、取消和再次准备，A/C 各准备一次。三端完成首局和两次局间配置同步，以受控鼠标移动和场外伤害结束三小局。三个终帧为 seq 1999、3120、4066，三端每个终帧的 World 哈希、比分和名次一致，最终比分 `3/0/0`。三端用 Q 返回主菜单时保留 Steam 会话，之后正常关闭，退出码均为 0。A 关闭进程时仍打印 IPC 断言，原文随 stderr 保留。

本轮比对正式客户端的阶段与终帧日志。实际购买操作、技能战斗手感、终帧击杀音画和同进程开启第二场仍待验收。自动报告和三端原始日志保存在本地 `target/steam-v81-ffa-20261120T124743/gui-v81-20261120T131523/`。

后续实测 `gui-v81-reopen-20261120T132233` 确认三台正式客户端保持原进程，连续通过主菜单建房或搜索加入，完成两个不同 Steam 大厅的一小局 FFA。两场均从 seq 0 和第一小局配置开始，分别在 seq 1137、1122 结算，两场的比分各为 `1/0/0`。每场三端终帧哈希和名次一致，均按 Q 返回主菜单，最终真实退出码为 0。两场使用受控移动和场外伤害，音画与技能交战不在本轮验收范围。

### v81 对局中换主与旧房主归队

首次 `steam-v81-migreturn-20261120T132928-b8cb7624` 三端收齐 seq 0–39，之后隔离探针只等待 B 当选而超时。这次未记录实际 owner。修正后的探针从 Steam 读取实际 owner，控制器允许任一剩余节点完成接管。原报告和原版报告器重放结果均保留。

实测 `steam-v81-migreturn-20261120T133241-c54cbabc` 中 Steam 实际把同一大厅的所有权交给 C。C 收到的更高 seq 41 快照夹具无法解码，接管沿用三端共同应用 seq 39 后的 World，从 seq 40 恢复。C 在继续产帧前暂停并等候 A 归队。A 恢复原槽 0，B 保留槽 1，三端完整应用 seq 0–239，输入条目、World 哈希和产帧角色一致。迁移协议 PASS，收尾 FAIL。真实退出码为 A/B/C `0/1/0`，B 最后记录离房，看门狗未触发，缺 `result.json`。证据位于本地 `target/steam-v81-migreturn-20261120T132806/`。此轮使用受控离房和独立无界面探针，尚未覆盖图形客户端的自动选举、真实中断或学习期换主与交易交错。

### v81 商店最后一笔卖出

实测 `steam-v81-shop-20261120T133822-3ada7ee8` 用真实 Steam、正式配置消息和 World 做两小局对照。C 每次先买速度靴，向 Host 上报，再于本地学习期最后一次更新卖出。第一小局 Host 在 `PlayerCfgAll` 前收到卖出，三端以 45 金、空靴位和无鞋速开战。第二小局探针把卖出配置留到 C 收到 `PlayerCfgAll` 后才发送。Host 在广播后约 11.36 ms 收到它，三端仍以卖出前的 43 金、速度靴和鞋速开战。C 成功卖出时为 47 金。该间隔来自 A 的本机单调时钟。三端 120 帧输入及 World 均一致，退出码均为 0。探针控制了消息先后，尚未测量正式 GUI 中的发生频率。证据在本地 `target/steam-v81-shop-cutoff-20261120T133701/`。

### v82 商店截止、配置核对与开战

商店截止后继续显示至少 3 秒，停止接受买卖、升级和战斗输入。客户端自动提交带轮次的 `PlayerCfgFinal`，房主按真实发送者校验槽位，只收每个槽位的第一份有效冻结配置。常规 `PlayerCfg` 继续用于购物期的增量同步。房主广播完整 `PlayerCfgAll`，各端应用并逐项核对，客户端自动返回该整包的摘要。房主在满 3 秒且仍参与开战的客户端均已核对后才生成首帧，客户端也要满 3 秒并收到权威帧才离开商店。超过当前等待上限的槽位走已有掉线和归队流程，掉线玩家沿用房主已知配置。这个核对验证各端应用的是同一份配置，购物仍采用现有客户端交易逻辑。

首次 v82 GUI 实测中，第一小局顺利开战并一致结算。下一次购物时，B/C 套用了同轮号的旧快照，将 30 秒购物倒计时对齐为 0，随后触发了配置等待超时。客户端现在只接受 `Learning` 状态且基线不早于下一待消费帧的快照倒计时。离线回归覆盖了同一轮号的过期快照、战斗快照及有效的新商店快照。

修正后的 `gui-20261120-shop-v82-boundary` 通过真实 Steam 大厅执行两个小局。三端从各自截止到开始战斗的日志间隔分别为 A `3.087 / 3.087` 秒、B `3.131 / 3.074` 秒、C `3.082 / 3.081` 秒。第一小局在 seq 1212、第二小局在 seq 3129 结算，三端各终帧 World 哈希、比分和名次一致。三端退出码为 0，没有配置超时和 DESYNC 日志。实测报告与原始日志位于 `target/shop-transition-v82/gui-20261120-shop-v82-boundary/`，首次实测保留在相邻的 `gui-20261120-shop-v82/`。截止瞬间卖出、摘要不匹配和旧快照的场景已通过离线回归。尚未实测截止瞬间交易与房主迁移或断线交错。

三机快速回归使用房主的 `O → 玩法` 修改首轮配置期和局间配置期，两个字段都允许 5–180 秒。测试选用首轮 10 秒、局间 5 秒，相比默认的 40/30 秒，两次购物共缩短 55 秒。房主发布后 B/C 均自动取消准备，再次准备后进入对局。第一小局结算至第二次截止分别为 A/B/C `5.005 / 5.018 / 5.013` 秒，额外的只读过渡仍为 3 秒。两小局的结算 World 哈希和比分三端一致，退出码均为 0。使用原 v82 构建和真实 Steam，报告在本地 `target/shop-transition-v82/gui-v82-short-shop-1795184945732/gui-report.json`。

主动离开对照 `gui-v82-shop-leave-1795185198868` 沿用 10/5 秒设置。C 在首轮购物尚未截止时，经退出菜单返回主菜单并发送正式 `Leave`。A/B 仍走完整核对，房主截止后 3.120 秒发出 seq 0，权威帧保留三个槽位。A/B 在 seq 1628 一致结算，World 哈希为 `3b1351718023df2a`，无配置等待超时或 DESYNC，三端退出码均为 0。报告和日志位于本地 `target/shop-transition-v82/gui-v82-shop-leave-1795185198868/`。此轮验证客户端主动离开，意外断线、归队和房主离开属于后续场景。

主动离开后归队也使用 10/5 秒。首次 `gui-v82-shop-rejoin-1795185409641` 中，C 在首轮购物离开，开战后按 Y 返回同一大厅，从快照 seq 210 恢复到槽 1，之后又经历一次停帧并从 seq 450 恢复。B 在首次进入商店时使用了尚未更新的判活时间，第一帧误报已静默 37.3 秒。已在大厅转入首轮商店时初始化客户端判活时钟。C 首次恢复后的停帧原因仍待确认。

修正后复测 `gui-v82-shop-rejoin-clock-1795185603134`，B 没有进入错误的迁移探测。C 在同一进程按 Y 回到原大厅，从 seq 180 快照恢复到槽 1，之后持续推进且未再次探测。三端均在 seq 2312 结算，World 哈希 `98f56a99f0675d63`、比分和名次一致，退出码均为 0。原始日志和报告分别位于 `target/shop-transition-v82/gui-v82-shop-rejoin-1795185409641/` 和 `target/shop-transition-v82/gui-v82-shop-rejoin-clock-1795185603134/`。这两轮使用主动离开和同进程归队。

只读购物过渡中的房主离开实测 `gui-v82-cutoff-host-leave-1795185815821` 也使用 10/5 秒。A 的退出菜单命令于本机截止后约 2.14 秒完成，退出前没有发出战斗首帧。B/C 均收到正式 `Leave`，Steam 将房主交给 C。C 从 seq 0 接管，B 安装同一基线。系统暂停期间没有战斗推进。由 C 通过正常菜单恢复后，两端重新截止、核对配置，C 在新的截止后 3.116 秒发出 seq 0。B/C 在 seq 1269 一致结算，World 哈希 `24ad2c1bc0ce9c22`，三台进程退出码均为 0。此轮仍保留 A 的世界槽位。由测试驱动 B/C 主动出界后，A 槽按现行规则取得轮胜分。原始日志和报告保存在本地 `target/shop-transition-v82/gui-v82-cutoff-host-leave-1795185815821/`。此轮未安排截止瞬间交易、意外断线或旧房主归队。

此缺口是配置截止时序，帧同步一致性无法发现三端共同采用旧状态。当前 `HostGather` 在 `all_cfgs()` 达成并累计等待若干次后收集，同轮的学习期上报和最后确认走同一种 `PlayerCfg`。后续应为本轮明确提交最终配置的在线玩家单独记录状态，再由房主提交 `PlayerCfgAll`，并覆盖截止时掉线和换主的处理。[HostGather](../../client/src/main.rs#L7857) · [普通配置发送](../../net/src/lockstep.rs#L1823)

换主方面，现有客户端会在同一学习阶段、同轮、同帧及同槽时保留本机较新的档案。Rust 回归补测 C 的卖出覆盖仍含靴子的旧快照，并保留 B 已进入快照的买入。跨配置截止的组合以及正式 GUI 的换主仍待验证。旧快照被人工安装后，重新上报却覆盖房主已接纳购买的低层反例仍可复现。[客户端合并](../../client/src/steam.rs#L46) · [低层回滚反例](../../net/src/lockstep.rs#L3343)
