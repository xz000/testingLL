# Steam 对局阶段调整方案

2026-12-28 · [v119 验收与上传记录](STEAM_V119_RC.md)。Steam 正式版和 Demo 均已上传 RC02，默认分支由发行者手动切换。下方 12 月 12 日至 16 日的实验来自 v116、v117，保留当时的加赛规则和结果。原始反例见[审查记录](STEAM_MATCH_FLOW.md#L1)。

## 2026-12-26 · 统一帧发布范围

统一帧的第一个发布目标是 **Steam 默认个人混战**。[房主入口](../../client/src/main.rs#L10056)和[时间线检查](../../client/src/steam/timeline.rs#L84)都限制为模式 1、队伍数 1。其它模式保留原先的商店和战斗流程。下表保留联调期的分项计划，当前验收进度见页首。

| 先后 | 玩家需要的能力 | 可沿用的实现 | 还需要的验证或工作 |
|---|---|---|---|
| 已跑通 | 开房、更改规则后重新准备、首轮及局间购物、180 帧过渡、战斗、结算 | 第 0 帧、[统一时间线](../../client/src/steam/timeline.rs)、[GUI 驱动](../../client/src/steam/timeline/opening/gui.rs)，下文保留各次实际构建和局限 | 最终包复验多轮、下一局、末帧交易与不同刷新率。不要让一名客户端拖慢全局。 |
| 已跑通部分场景 | 同进程 Y 归队、换主、再次换主 | 使用 Steam 当前 owner，按开局名单恢复到原槽位。购物、战斗分别有三机证据 | 继续覆盖暂停、落后回退和交接时跨阶段。对实机未覆盖的边界保留离线反例。 |
| 已跑通正常重启 | 重启后回到同一局，包括缺席期间换主 | [本机归队记录](../../client/src/steam/timeline/opening/gui/returning/checkpoint.rs)与[当前房主快照校验](../../client/src/steam/timeline/opening/recovery.rs) | 实测为正常关闭窗口，未模拟崩溃或断电。过期、账号不符、其他局的快照均不能恢复。 |
| 已接入检测 | 客户端发现同一帧的世界状态与房主不同 | [统一帧核对](../../client/src/steam/timeline/opening/gui/checks.rs)记录首次差异并显示警告 | 暂不做自动恢复。保持正常推进，不请求纠正快照，不强制重连，不等待其他人确认。补帧、Y 归队和换主保持独立。 |
| 已接入本机录制 | 统一帧对局录像和可选聊天轨 | [录像入口](../../client/src/steam/timeline/opening/gui/recording.rs)与[格式及使用说明](STEAM_LOBBY_CHAT.md)。玩家分别决定本机录什么，普通录像不含聊天正文 | 仅同一构建的离线重演。归队快照以前缺席的操作无法重演。未做游戏内观看界面。[战绩开关](../../client/src/appid.rs#L45)在正式版和 Demo 都已关闭，不列入统一帧发布工作。 |
| 4 | 玩家拿到的安装包与验收包一致 | [打包脚本](../../publish.ps1#L65)已启用统一帧，v10119 只用于历史联调 | 上传前逐文件对比候选包清单。新旧邀请与归队、完整客户端及各自 AppID 的测试范围见 [v119 验收](STEAM_V119_RC.md)。 |

### 统一帧全程聊天 · 2026-12-26

本地联调版 v10119，EXE `E134089E914FD4C68B7293964A56B2E5CC0F696DC091F7E5B2D941C96AD0DB3D`。从等待房间到最终结算，默认按 Shift+Enter 或点击打开[聊天](STEAM_LOBBY_CHAT.md)。商店单按回车仍购买，截止后的 180 帧单按回车既不交易也不打开聊天。聊天框打开时，回车交给输入法或聊天，按 Q 不离开结算。跨阶段保留草稿、历史和发送节流。

[相对 72ED88E1 的六文件差异](../../target/gui-unified-v10119/whole-match-chat-20261226/change.patch) · [离线报告](../../target/gui-unified-v10119/whole-match-chat-20261226/offline-report.json) · [构建清单](../../target/gui-unified-v10119/whole-match-chat-20261226/package/manifest.json) · [校验清单](../../target/gui-unified-v10119/whole-match-chat-20261226/SHA256SUMS)

- [工作区](../../target/gui-unified-v10119/whole-match-chat-20261226/workspace.log) 1000 通过，39 忽略。[Demo 客户端](../../target/gui-unified-v10119/whole-match-chat-20261226/demo.log) 344 通过，3 忽略。未将重复运行的用例相加。[两轮录制回归](../../client/src/steam/timeline/opening/gui/recording/tests.rs)验证各轮购物、截止过渡、战斗各一条测试消息，独立解码回合、阶段、槽位与回放位置，验证录像及聊天配对。结算后无录制句柄。
- 2026-12-27 北京时间用 A、C 完成[两小局聊天实测](STEAM_LOBBY_CHAT.md#全程聊天双机实测)，B 的 Steam 所在桌面检测到锁屏，三机未执行。游戏和聊天通过，C 回到主菜单后关闭进程异常，整体失败。此前三机的结果只属于相应的旧构建。
- 后续优先核验实键 Shift+Enter、中文选词和关闭窗口。三机复验增加未发言的第三名接收者，保留各端的真实退出码。聊天测试无需镜头跟随作为前置条件。

### 购物截止后的回车、聊天与镜头 · 2026-12-26

[修前实测](../../target/gui-unified-v10119/shop-cutoff-20261226/test-v10119-shop-cutoff-20261226T123838-cecaba5-1/report.json) · [修后实测](../../target/gui-unified-v10119/shop-cutoff-fixed-20261226/test-v10119-shop-cutoff-fixed-20261226T124627-062847e-1/report.json) · [本次差异](../../target/gui-unified-v10119/shop-cutoff-fixed-20261226/change.patch) · [三端按键控制器](../../target/gui-unified-v10119/shop-cutoff-fixed-20261226/check.py) · [修前证据](../../target/gui-unified-v10119/shop-cutoff-20261226/test-v10119-shop-cutoff-20261226T123838-cecaba5-1/SHA256SUMS) · [修后证据](../../target/gui-unified-v10119/shop-cutoff-fixed-20261226/test-v10119-shop-cutoff-fixed-20261226T124627-062847e-1/SHA256SUMS)

在 v10119 的 18 秒首购中，最后一笔可成交的权威帧为 1079。此帧末尾已按档案准备好 World，`MatchPhase` 已是 `Fighting`，但 1080–1259 仍停在“购物已截止”，1260 才开始物理。原聊天只看 `Fighting` 和旧同步状态，导致此时再次按回车会进入聊天。原镜头只排除了首购，第二轮还会与商店争用数字键、方向键和滚轮。

[统一界面判断](../../client/src/main.rs#L3280)复用对局已有的过渡状态。72ED88E1 中，战斗聊天、镜头控制、停止键的输入法处理和战斗提示均等到正式开战。购物仍允许回车、等号或自定义购买键。剩余不足一秒时倒计时显示 1 秒。截止后保留配装、禁用交易按钮、清除点击区域并隐藏操作提示。仍可用原有菜单或暂停功能。未修改购物扣款规则、权威帧、网络包或过渡时长。此后全程聊天只保留了单按回车的冲突保护。

| AppID 908660 三机 GUI 无注入 | 修前 D98593D3 | 修后 72ED88E1 |
|---|---|---|
| A 在截止前确认、截止后按退格 | 1079 买鞋，未卖出 | 1078 买鞋，未卖出 |
| B 在截止前确认并在 1090 后再次回车 | 1066 成交一次，第二次误开聊天 | 1066 成交一次，未开聊天 |
| C 只在 1090 后回车 | 未扣款，误开聊天 | 未扣款，未开聊天 |
| B、C 进入战斗后按 E | 两端均无非文本按键记录 | 两端均在 1272 后记录 KeyE |
| A 战斗中回车打开聊天 | 1300 后打开 | 1300 后打开 |
| 同一报告器 | 84/88，四项输入检查失败 | 88/88，全通过 |

两场各自的 0–2405 帧三端输入与 World 哈希逐帧一致，每场 B、C 在线核对各 81/81，六份录像均能重演到结算。三端退出码均为 0。修后 A 有一次 Steam 网络线程等锁 78 ms 提示。两场各自随机开图，不跨场比较 World 哈希。按键由节点读到本机帧日志后投递，表中交易取实际入帧序号，聊天与按键取紧邻的上一条已执行帧。E 只验证未被聊天截获，不据此断言成功施法。

另一次 72ED88E1 两小局镜头用例中止。[现场复核](../../target/gui-unified-v10119/shop-camera-20261226/test-v10119-shop-camera-20261226T124923-ec85b17-1/partial-report.json) · [43 项校验](../../target/gui-unified-v10119/shop-camera-20261226/test-v10119-shop-camera-20261226T124923-ec85b17-1/SHA256SUMS)。三端均收到战斗中的数字 2。B/C 在 1317 后记录跟随开启，A 未记录，控制器等待该条件超时。三端共同执行 0–2490 的每帧输入和 World 哈希一致，进程退出码均为 0。第二轮商店按键未执行。A 保存的设置为 `key_cam_follow=2`、`edge_scroll=1`。[同帧手动平移优先](../../client/src/main.rs#L2644)，但缺少按键发生时的鼠标位置，无法确认是否触发。保持设置不变，后续单独核验。

### 随机地图在换主、重启归队后保持一致 · 2026-12-26

[三机报告](../../target/gui-unified-v10119/seed-return-20261226/test-v10119-seed-return-20261226T122837-2d1ba7a-1/report.json) · [应用帧和录像逐条对照](../../target/gui-unified-v10119/seed-return-20261226/test-v10119-seed-return-20261226T122837-2d1ba7a-1-coverage.json) · [开局与快照核对](../../target/gui-unified-v10119/seed-return-20261226/test-v10119-seed-return-20261226T122837-2d1ba7a-1-seed.json) · [原始证据清单](../../target/gui-unified-v10119/seed-return-20261226/test-v10119-seed-return-20261226T122837-2d1ba7a-1/SHA256SUMS) · [控制器](../../target/gui-unified-v10119/seed-return-20261226/check.py) · [离线核对脚本](../../target/gui-unified-v10119/seed-return-20261226/verify-seed.py)

本轮复用下方随机种子构建（AppID 908660、v10119、EXE SHA-256 `D98593D37AD86F0249DA1EF9E17D7A2E306CD05B5D666A84CB7278A1C1CDBC47`）。三人各买一双鞋进入战斗。B 正常关窗并重启，先停在菜单。原房主 A 离场，C 接管。A 同进程归队，B 再按 Y 从新房主取得状态。B 在归队后发起两次暂停、恢复。三端结算相同，4 个游戏进程退出码均为 0，自动检查 70/70 通过。

| 证据 | 下一帧 | 快照中 World 对应的帧 | 同帧 World 哈希，与 C 一致 |
|---|---:|---:|---|
| B 重启时读取的本机记录 | 1873 | 1872 | `7f6f92579dbfc224` |
| C 消费完排队的 2132–2135 后接管 | 2136 | 2135 | `219be21f5f837fdc` |
| A 按 C 的快照归队，保留槽 0 | 2153 | 2152 | `5f534fd8a62cf5e3` |
| B 按 C 的快照归队，保留槽 2 | 2412 | 2411 | `333bbb038f55e33b` |

三端开局日志和五份录像均使用种子 `12841984086666711390`。将录像匿名槽号在内存中还原为原名单后，开局记录逐字节一致，包含房号、局号和规则。上表四份快照中的轮次种子均为 `12841984086666711391`，符合[首轮开战递增一次](../../game-core/src/world.rs#L5807)的规则。三份录像内的接管或归队快照还原名单后，全包哈希与实机日志一致。B 从当前房主的 2412 继续，没有把旧档的 1873 当作当前进度。

C 连续执行 0–6203。A 缺席 2136–2152，B 缺席 1873–2411。三端共同执行 5665 帧，A/C 另有 522 帧重叠，所有重叠帧的权威输入和 World 哈希均一致。三端作为客户端时分别完成 136、189、71 次在线核对，均匹配。终局 World 哈希 `05f3c1d31e0ba59a`。每端实际执行的帧在本机录像中均按原序出现一次。C 全程录像和 A、B 归队后的录像均可离线重演到结算。A、B 离场前两段缺少结束记录，验证器按预期拒绝。B、C 可选聊天轨分别匹配 1、2 条，A 未生成聊天轨。

[离线反例](../../target/gui-unified-v10119/seed-return-20261226/offline-mismatched-anchors/results.json)对三份可重演录像各做两个副本，分别只改快照中的开局种子或 World 轮次种子，再重算快照校验值。六份均在[恢复检查](../../client/src/steam/timeline/opening/recovery.rs#L208)被拒绝，提示 `bad replay anchor`。这是对本地回放的检查，未向实机注入错误数据。

三端 stderr 各记录一次 Steam IPC 断言，B 首进程另有一次 55 ms 服务线程等锁提示。未见本轮丢帧、核对不一致或异常退出。此次仅验证正常离场和正常关窗重启，未模拟断网、断电、进程崩溃或跨轮换主，未实测 Demo。

### 统一帧 FFA 每场随机地图种子 · 2026-12-26

已在 v10119 联调版实现。[房主](../../client/src/steam/timeline/opening/gui.rs#L283)用系统随机源 `getrandom::u64` 生成种子。[开局门控](../../client/src/steam/timeline/opening/gui.rs#L21)为待开的这一场暂存种子，取消准备和重启倒计时不会反复抽取。换房号会重新抽取。正式开局或返回主菜单会清掉门控。读取随机源失败时提示错误并回主菜单。普通版、训练场、冰面与柱子规则、地形开关都未修改。

开局仍使用 [CBO2 第 0 帧](../../client/src/steam/timeline/opening.rs#L46)。三端从中取相同种子构建 World，同一场后续各轮仍走原有轮次推进。[恢复](../../client/src/steam/timeline/opening/recovery.rs#L180)和录像使用已提交的种子。未增加网络消息。随机取值允许偶然重复，也允许某些地图的冰面覆盖出生点。

[三机 GUI 报告](../../target/gui-unified-v10119/match-seeds-20261226/test-v10119-match-seeds-20261226T073014-ab7ef3b-1/report.json) · [同规则只换种子的离线对照](../../target/gui-unified-v10119/match-seeds-20261226/test-v10119-match-seeds-20261226T073014-ab7ef3b-1-layout.json) · [原始证据清单](../../target/gui-unified-v10119/match-seeds-20261226/test-v10119-match-seeds-20261226T073014-ab7ef3b-1/SHA256SUMS) · [本次源码差异](../../target/gui-unified-v10119/match-seeds-20261226/seed-only.patch)。AppID 908660，三端 EXE SHA-256 为 `D98593D37AD86F0249DA1EF9E17D7A2E306CD05B5D666A84CB7278A1C1CDBC47`。使用与下方固定种子基线相同的两局流程，A 房主，B、C 客户端。每台都仅启动一个游戏进程。

| 对局 | 三端开局日志和录像中的种子 | 连续帧 | B、C 在线核对，各自 | 离线复算首轮地形 |
|---|---|---|---|---|
| 第一局 | `439237421274309188` | 0–2405 | 81/81 | 1 片冰面，3 根柱子 |
| 第二局 | `14405088403547128562` | 0–2285 | 77/77 | 2 片冰面，3 根柱子 |

三机 126 项检查全部通过。两局合计 4692 帧，三端逐帧输入及 World 哈希均一致，六份录像分别完整重演，三端退出码 0。离线按两局各自的规则及购买内容重建，均复现实机开战及结算哈希。各自只换另一局的种子后，出生位置和地形跟随种子改变。[录像副本反例](../../target/gui-unified-v10119/match-seeds-20261226/offline-swapped-seeds/results.json)仅交换两份录像头中的种子，保留原有校验值，两个副本均在第 0 帧被拒绝，原件仍通过。

[新增回归](../../client/src/steam/timeline/opening/gui/tests.rs#L34)覆盖取消准备、换房、随机源失败、0 和最大种子、三端第 0 帧、轮次回绕及检查点恢复。[统一帧工作区](../../target/gui-unified-v10119/match-seeds-20261226/unified-workspace.log) 992 通过、39 忽略；[Demo 客户端](../../target/gui-unified-v10119/match-seeds-20261226/unified-demo.log) 336 通过、3 忽略。换主和重启归队的后续实测见上节。

### 结算回菜单，同进程再开一局 · 2026-12-26（改动前）

[两局报告](../../target/gui-unified-v10119/two-matches-20261226/test-v10119-two-matches-20261226T071226-c306737-1/report.json) · [原始记录清单](../../target/gui-unified-v10119/two-matches-20261226/test-v10119-two-matches-20261226T071226-c306737-1/SHA256SUMS) · [控制器](../../target/gui-unified-v10119/two-matches-20261226/check.py) · [独立校验](../../target/gui-unified-v10119/two-matches-20261226/report.py)。与下方连续三轮使用相同的 v10119 EXE，AppID 908660，三端 GUI 均使用临时配置和 `--no-audio`。A 开房，B、C 加入。第一局结算后各自按 Q 回到主菜单，A 经 3 → H 新建三人房，B、C 经 3 → J 只看到该新房号，再确认加入。两局均仅一轮，缩圈延迟 1 秒、总时长参数 14 秒。未移动或主动施法。

| 核对项 | 第一局 | 第二局 |
|---|---|---|
| 购物 | 每人 20 金，18 秒，三人都买一级靴并学陨石 | 每人 25 金，16 秒，A 只学陨石，B 只买一级靴，C 不操作 |
| 冻结时余额，按机器 A / B / C | 1 / 1 / 1 | 11 / 20 / 25。A 收到 Learn，B 收到 Boots1，均为初次购买 |
| 连续序号与实时 World 核对 | 0–2405，B、C 各 81/81 | 0–2285，B、C 各 77/77 |
| 结算，按机器 A / B / C | 0 / 0 / 1 | 0 / 0 / 1，C 没有累积成 2 |
| 录像与聊天 | 三份对局录像相同，B、C 仅保存 B 的一条测试消息 | 三份对局录像相同，B、C 仅保存 C 的另一条测试消息。上局录像摘要保持不变 |

119 项检查通过。三端每台均只启动一次，退出码 0。两次返回主菜单后，各机归队检查点均为 0 个。两局房号和对局 ID 均不同，重新准备后各自从第 0 帧推进。每局三端逐帧输入及 World 哈希一致。六份录像逐帧比对通过并可独立重演。四份聊天文件与所属录像配对通过，聊天位置使用各自本机实际接收时的进度。96 项文件摘要复核通过。

结算 Q 走 [reset_to_main_menu(false)](../../client/src/main.rs#L7971)，回收 transport 到 [SteamSession::adopt](../../net-steam/src/session.rs#L685)，[房号切换](../../net-steam/src/transport_steam.rs#L221)清本地队列并过滤旧房间包。新局用 [Opening](../../client/src/steam/timeline/opening.rs#L145) 重建世界、档案与时钟。另有 6 条定向离线回归通过，覆盖旧房间第 0 帧、错误房主和名单、过期编辑、旧局恢复及哈希清场。实测没有人为注入延迟旧包，也没有更换房主。

### 历史原因 · 固定种子令每场首轮地形重复

改动前复核了本机 v10119 测试目录中的 7 个不同对局 ID，各录像的开局种子均为 `20260812`。联调房主当时为新对局分配 ID，却始终使用[固定种子](../../client/src/main.rs#L275)。[开战时](../../game-core/src/world.rs#L5802)先掷冰面，再递增轮次种子生成出生环和柱子。因此同一场内各轮可以变化，另开一场则从相同布局开始。

- [独立进程复算](../../target/gui-unified-v10119/two-matches-20261226/test-v10119-two-matches-20261226T071226-c306737-1-layout.json)分别以本次两局的规则和购物内容重建全新 World，均复制了实测开战和终局哈希、1146 个战斗步和唯一存活槽位。三人首轮的两个冰面中有一个覆盖槽位 1（本次 C）的出生点。[站在冰面上不扣岩浆血](../../game-core/src/world.rs#L1216)。[只关闭冰面](../../target/gui-unified-v10119/two-matches-20261226/test-v10119-two-matches-20261226T071226-c306737-1-ice.json)时出生坐标不变，两局都无人存活。
- [默认规则离线对照](../../target/gui-unified-v10119/two-matches-20261226/default-ice-results.txt)不购物，不操作，使用 10 / 90 秒缩圈参数。第 3906 个战斗步槽位 1 仍为 100 HP，另两人均为 0 HP。只关闭冰面则三人均为 0 HP。换种子也能改变结果。这里的胜负只适用于静止对照，不能推算正常操作下的胜率。
- 采用独立的系统随机源。原先 7 个样本的时间戳对局 ID 均为 100 的倍数，[冰面开关](../../game-core/src/world.rs#L5612)使用[生成器取模 2](../../game-core/src/rng.rs#L29)，直接拿这类 ID 作种子会限制结果。

### 无边框全屏与连续三轮 · 2026-12-26

[三机 GUI 报告](../../target/gui-unified-v10119/fullscreen-three-rounds-20261226/test-v10119-fullscreen-rounds-20261226T070315-c4727f4-1/report.json) · [录像逐帧核对](../../target/gui-unified-v10119/fullscreen-three-rounds-20261226/test-v10119-fullscreen-rounds-20261226T070315-c4727f4-1-coverage.json) · [原始证据校验清单](../../target/gui-unified-v10119/fullscreen-three-rounds-20261226/test-v10119-fullscreen-rounds-20261226T070315-c4727f4-1/SHA256SUMS)。v10119，AppID 908660，三端 EXE SHA-256 为 `3DD44F1FC4A73332AD86478F9D3C72A3F1AEB75AFE09D2387D6D54D6955C3EE2`。A 房主和 C 使用窗口，B 在[本机菜单](LOCAL_SETTINGS.md)切换并保存无边框全屏，重启后加入房间。

- 同一场三轮 FFA。首轮购物 18 秒，后两轮各 16 秒，每次冻结 180 帧。三人各自首轮买一级靴并学陨石，第二轮升二级靴，第三轮升三级靴并从一级升级陨石。15 条操作都在预期轮次和槽位成功。缩圈与岩浆触发结算，未测试主动施法。
- 三端在 2405、4691、6977 帧结算。第二轮无人存活，未增加轮胜分。最终按槽位得分为 1、1、0，三端均从第三轮进入 Finished，没有加赛。未截图核对平局标题。
- 0–6977 帧连续，三端逐帧输入和 World 哈希一致。B、C 在线核对各 239/239。A 关闭录像，B 只录对局，C 同时启用聊天但本场无消息，未生成空聊天轨。两份游戏录像字节相同，同构建各重演 6978 帧，逐帧核对无缺漏。三端退出码均为 0，77 项文件摘要复核通过。

本次覆盖同一局内跨轮。结算后不退出进程再开一局的验证见上方同进程两局记录。

### 统一帧本机录像 · 2026-12-26

仅用于 v10119 联调，AppID 908660。前两场测试构建 SHA-256 为 `D94B7279BB80813B309B9B6A7FE9817F50187AB3526BC4DBA481ED55B3BFFE49`。三机 GUI 使用 `--no-audio` 和临时设置目录，通过启动参数指定录制项，不改玩家设置。

- [三种选择同局实测](../../target/gui-unified-v10119/replay-local-20261226/test-v10119-replay-local-20261226T021509-3bd634a-1/report.json)。A 房主关闭，B 只录对局，C 同时录聊天。三端购买靴子、战斗、暂停、恢复并完成结算，0–6203 全部输入及 World 哈希一致。B/C 在线核对各 207/207，离线重演各 6204 帧。A 没有录像文件。B/C 游戏录像 SHA-256 相同。仅 C 有聊天轨，独立解析得到位置 1714 的 B 战斗消息和位置 1854 的 C 暂停消息。三端退出码 0。B 离开后 stderr 有 IPC 断言，未观察到录像或结算丢失。
- [独立副本反例](../../target/gui-unified-v10119/replay-local-20261226/offline-negative/results.json)。聊天文件缺失、截断、版本错误或配对指纹错误均不影响对局重演，聊天校验拒绝。录像本身截断或多尾字节时两个校验均拒绝。原始样本未改动。
- [离线测试](../../client/src/steam/timeline/opening/gui/recording/tests.rs)覆盖两轮、序号重复、检查点错误、归队片段与换主回退。回退至前一轮是对文件顺序的压力测试，不代表线上协议允许任意回退。在线不同步仍只警告。

#### 接任者遗漏已执行帧

首次换主预检发现 [B 忙](../../target/gui-unified-v10119/replay-return-20261226/test-v10119-replay-return-20261226T021843-b1c4698-1/controller.jsonl)，未启动。确认空闲后才开始。[换主实测](../../target/gui-unified-v10119/replay-return-20261226/test-v10119-replay-return-20261226T021910-1cd7cbc-1/report.json)中，B 正常关窗重启，A 离开后 C 接任，A、B 分别从 2125 和 2349 归队，恢复后 B 连续两次暂停和恢复。三端共同执行 5712 帧，差异为零。A/B 离场前的录像被完整性校验拒绝，归队段分别重演 4079 和 3855 帧。

C 的终局重演通过，但[录像覆盖核对](../../target/gui-unified-v10119/replay-return-20261226/test-v10119-replay-return-20261226T021910-1cd7cbc-1-coverage.json)失败。C 执行了 6204 帧，仅写入 6201 帧。接任时消费的 2108–2110 已反映到 2111 的快照，但当时只在正常 GUI 步进时记录操作。[关闭诊断日志的回归](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L28)先复现了相同遗漏。修复后[接任时](../../client/src/steam/timeline/opening/gui/migration.rs#L156)和[正常步进时](../../client/src/steam/timeline/opening/gui.rs#L497)通过同一个入口记录实际执行的帧。未改变接管、暂停、快照和恢复流程。

验收应同时看重演结果和本机执行日志。对启动时匿名化的第 0 帧，用本场已核实的槽位还原名单后核对。其余普通帧直接比对逐帧编码指纹和顺序。归队期间未在本机执行的帧不计入要求，接管前已经从缓存执行的帧必须计入。

#### 修复后复测

[三机复测](../../target/gui-unified-v10119/replay-return-fixed-20261226/test-v10119-replay-return-20261226T022530-0113617-1/report.json)使用 `3DD44F1FC4A73332AD86478F9D3C72A3F1AEB75AFE09D2387D6D54D6955C3EE2`。换主前后的控制器、节点脚本和基础报告器逐字节一致。追加[独立输入核验](../../target/gui-unified-v10119/replay-return-fixed-20261226/audit-inputs.py)，用同一脚本回查前一构建也能检出 2108–2110 遗漏。

| 本机 | [实际执行／录入帧数](../../target/gui-unified-v10119/replay-return-fixed-20261226/test-v10119-replay-return-20261226T022530-0113617-1-coverage.json) | 离线重演与聊天 |
|---|---|---|
| A，原房主 | 6192／6192 | 离场前未完结，归队后从 2087 开始重演 4117 帧。仅录像。 |
| B，关窗重启 | 5776／5776 | 离场前未完结，归队后从 2315 开始重演 3889 帧。后段聊天文件仅含归队后的一条。 |
| C，新房主 | 6204／6204 | 从第 0 帧重演，接管前连收 2070–2074 五帧，均完整写入。接管后从 2075 继续。两条消息分别在接管前和接管后。 |

三机共同执行的 5776 帧逐帧输入及世界哈希一致。B 归队后连续两次暂停和恢复，三端同在 6203 结算。A、C 和 B 两个游戏进程退出码均为 0。A/B 未完结前段的离线校验退出码为 1，符合预期。C 的承接状态没有回退，此轮未实测跨回合回退。

#### 不传录制参数的设置菜单复测

[同一修复构建的三机报告](../../target/gui-unified-v10119/replay-settings-20261226/test-v10119-replay-settings-20261226T065303-3e30057-1/report.json)及[输入覆盖](../../target/gui-unified-v10119/replay-settings-20261226/test-v10119-replay-settings-20261226T065303-3e30057-1-coverage.json)。使用临时目录，三端不传录制参数。A 默认关闭。B/C 均通过真实设置菜单开启聊天，B 单独关掉聊天，C 关闭录像后重新开启聊天。两台都正常退出再开游戏，检查不同 PID 和设置结果后加入 A 的房间。

三人都收到战斗和暂停时的两条数字测试消息。A 无录制文件，B 只有游戏录像，C 多一个独立聊天文件，两条消息位置为 1719 和 1872，阶段及发送者均正确。B/C 的游戏录像 SHA-256 同为 `76BC639BA286D8C28B7B054856BDF978AAB16A48B2DC323C9584F05C5627B847`，分别重演 6204 帧。三端 0–6203 全部一致，B/C 在线核对各 207/207，退出码均为 0。A 结束时有 IPC 断言，未观察到对本轮结算或文件的影响。未目视核验提示位置。

最终离线校验增加“只改变聊天开关，游戏文件逐字节相同”的回归。[统一帧工作区](../../target/checks-v10119-replay-final-workspace.log) 989 通过、39 忽略，[Demo GUI](../../target/checks-v10119-replay-final-demo.log) 333 通过、3 忽略。实机跑的是正式版 AppID 的联调构建。源码与修复构建的差异仅为对应测试文件。四场对局的文件清单共核验 233 项，网络配置及玩家日常设置未改。

### 战斗中连续换主 · 无注入

[三机 GUI 实测](../../target/gui-unified-v10119/battle-twice-20261221/test-v10119-battle-twice-20261221T060213-2064adf-1/report.json)，AppID 908660，沿用上一轮无注入构建 `CCCE3E3A…718D082`。三人先买鞋，18 秒商店、3 秒过渡，1259 结束进入战斗。只操作菜单离开和 Y 归队，由 Steam 实际选择接任者。没有指定谁当下一任房主。

| 交接 | 旧主离开时下一帧 | 接任时下一帧 | 旧主恢复 | B 跟随 | 快照核对 |
|---|---:|---:|---|---:|---|
| A → C | 1575 | 1575 | A 从 1591 继续，本机耗时 634 ms | 1639 | 两份匹配 |
| C → A | 2101 | 2101 | C 从 2114 继续，本机耗时 565 ms | 2106 | 两份匹配 |

A 在第一次交接中恢复到原槽位后才参与第二次接任。三端依次确认已执行 1799、2328，最终在 6203 结算。A、B、C 分别执行 6188、6124、6191 帧，无重复。共同 6116 帧以及每对端重合部分的输入与 World 全部一致，终局 World 摘要 `a61532bc305d4004`，积分与名次一致，退出码全 0。39 项证据与构建输入校验通过。此轮没有在战斗中人工施法，未覆盖强制断线和进程重启。

### 暂停状态与暂停余额

[修复前反例](../../target/rejoining-v10119-pause-red.log)中，原主收到玩家暂停后离开。接任端重新创建 HostLockstep，暂停消失，原本只剩 2 次的玩家恢复为 3 次。[统一帧接管](../../client/src/steam/timeline/opening/recovery/loss.rs#L308)在收完旧主队列、转移传输对象前，取现任客户端已收到的 PauseView。[接任者](../../net/src/lockstep.rs#L531)先核实完整名单、额度、发起人和倒计时，再继承到新房主，按 SteamID 对应原槽位。没有新增网络包，没有重放暂停命令。跟随和归队端仍从新主取得状态。

[联调测试](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L28)覆盖保持暂停、恢复倒计时进行中、已恢复后保留离线原主的次数、跟随端申请恢复。[异常输入测试](../../net/src/lockstep.rs#L3395)检查超额、缺人、重复身份、未知发起者和不合法倒计时不会改写额度。[统一帧工作区](../../target/pause-migration-v10119-unified.log) 975 通过，39 忽略。

**三机暂停中连续交接**。[实测报告](../../target/gui-unified-v10119/paused-twice-20261221/test-v10119-paused-twice-20261221T060852-3e94be7-1/report.json)与[控制时间线](../../target/gui-unified-v10119/paused-twice-20261221/test-v10119-paused-twice-20261221T060852-3e94be7-1/controller.jsonl)。AppID 908660，三端 EXE SHA-256 为 `42CDE6F2985B3632B6749C71A3B75A2C25D3CEB7CEE80897BB684D549F35AE5B`。B 用 F9、回车发起暂停，A 离开并归队，接任的 C 再离开并归队。C 和 A 两次接任均报告暂停生效、无恢复倒计时，按槽位 A、C、B 的余额均为 3、3、2。两次原主离开、接任、跟随、归队的下一帧全为 1410，恢复数据摘要同为 `66363232cefe7cf9`。B 再次按 F9、回车请求恢复，随后执行 1410。三端均在 6203 结算，World 摘要 `a61532bc305d4004`。A、B、C 实际执行 6204、6200、6204 帧，B 的 1406–1409 由快照覆盖。共同执行的 6200 帧与其余两两重合帧输入和 World 差异为零，三端退出码 0，41 项证据校验通过。另有 [Demo 统一帧 GUI 客户端离线测试](../../target/rejoining-v10119-pause-demo.log) 322 通过、3 忽略，未以 Demo 账号实测。

**观测限制**。B 的本地暂停视图在两次交接中都短暂变为 false。切换来源会[清空旧房主状态](../../net/src/lockstep.rs#L2114)，[迁移期间单独处理交接](../../client/src/steam/timeline/opening/gui.rs#L334)。此次没有提前执行 1410。仍需覆盖快照已收到而新主的暂停消息明显迟到的情况。继承边界是新主最后实际收到的状态。旧主来不及下发的变化没有保证。

## 2026-12-26 · 运行时核对，只提示

- 旧流程只在本地刚执行完该帧时尝试取一次房主哈希。统一帧按已执行的绝对帧号每 30 帧取样一次，另在阶段变化时取样。同一帧只取一次。核对时点在整帧应用后，包括该帧触发的开战准备或结算。只用现有 World 序列化，不追加玩家档案、金币或总分。购物期间只有档案变化的差异不能靠它发现。
- 房主发送[可选的单向核对消息](../../net/src/proto.rs#L132)，25 字节，不计 Steam 和房间封装。包含开局确定的 match_id、seq 和 World 哈希。只有当前房主的包能进入[有界收件箱](../../net/src/lockstep.rs#L2058)，不算房主活跃信号。客户端和房主各自先到的摘要最多各保留 32 项。换主、重新安装归队基线后清除旧记录。缺包或过期只表示未核对，不当成分歧或通过。
- 客户端首次发现差异时在日志写入局次、帧号、执行前阶段、房主、两侧摘要，保留屏幕警告。开诊断时另记每次实际配对。没有确认回包，不触发碰撞、输入、结算、快照或角色变更。快照仍只按原有归队、迁移流程处理。只靠两份摘要不能认定哪一端正确。
- [离线实测](../../target/checks-v10119-client-target2.log)在 3 个内存节点的第 509 帧给 B 少 1 点生命，故意延迟房主摘要。只有 B 检出分歧，未改写状态，三端继续执行到 511。另测末帧后才到、错误局号、过期与缺失。[网络测试](../../net/src/lockstep/dispatch_tests.rs#L721)覆盖伪造来源、换主、恢复边界和限长。[工作区](../../target/checks-v10119-full.log) 984 通过、39 忽略，[Demo 客户端](../../target/checks-v10119-demo.log) 328 通过、3 忽略。

**双机实测**。[自动报告](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/report.json)、[A 房主](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/A/stderr.log)、[C 客户端](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/C/stderr.log)、[原始记录校验](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/SHA256SUMS)。PC-B 会话检测到 LogonUI，未使用。A/C 运行统一帧 GUI v10119、AppID 908660，同一 EXE `5A88379B0472FEF82978F27FA562E32F6309C115467B93E2FEC8CA15C02E4BCB`。无注入，18 秒商店，双方各买一次鞋，C 战斗中暂停再恢复。双端 0–5535 输入及 World 摘要逐帧一致，结算、名次相同，末帧 World 为 `567433f290951000`。C 运行时配对 185/185，包含终局，全部与两端日志一致。30 次配对日志出现在下一帧执行后，可能是同次更新连跑两帧，不能单据此推断网络延迟。实机未制造分歧，未目视验证红条，也未在本构建重跑三机换主。

两端退出码 0。各有一次历史同类的退出 IPC 断言。控制器控制台沿用了三人脚本的购买数量字样，控制器日志缺 A 第 10 条命令对应的一行，实际为[准备键](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/A/10.cmd)。逐一比对两端命令文件和 [A Worker](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/A/worker.jsonl)、[C Worker](../../target/gui-unified-v10119/hash-check-20261226/test-v10119-hash-check-20261226T015257-db9bf36-1/C/worker.jsonl)，12+5 条均对应，原始记录未改写。31 项运行证据、94 项构建输入与 4 项随包文件的校验均通过。

## 2026-12-21 · 统一帧暂停与重启归队

[暂停规则](../../net/src/lockstep.rs#L675)保留每人额度和 180 tick 恢复倒计时，倒计时结束后不再另等 300 tick。恢复后同一个人或另一个人都可立即消耗自己的剩余次数，换主无需同步额外计时器。暂停中、倒计时中不接受重复暂停，未改暂停期间的输入策略。[两条反例](../../target/rejoining-v10119-pause-limit-red.log)在修改前均被旧冷却挡住，见[恢复与接管测试](../../net/src/lockstep.rs#L3395)。

统一帧客户端按 AppID、SteamID 保存最近一局的二进制核对资料。开局、归队成功、完成换主、阶段切换、正常离开时保存，局中每 10 秒刷新。结束或主动忽略时删除，过期按本机归队窗口拒绝。进程崩溃时最后一份记录可能落后。读取上限 512 KiB，使用[本机设置的原子替换](../../client/src/local_settings.rs#L1069)。文件校验和只查损坏。磁盘慢时同步刷新有卡顿风险，读写失败记日志，不中断对局。

主菜单在[取得真实账号后](../../client/src/steam.rs#L1296)加载记录。[本机解码](../../client/src/steam/timeline/opening/recovery.rs#L174)复用开局、规则、回合进度和快照检查。它只为原有 Y 归队流程提供核对依据，不能用本机存档接任或直接开始游戏。只有实际入房后核实当前房主、收到匹配同一局及槽位的权威快照才恢复。仍缺少广播给新主之前的最后操作时，归队本身无权覆盖新主的档案。

[离线反例及跨商店截止测试](../../client/src/steam/timeline/opening/gui/returning.rs#L108)覆盖账号、AppID、协议、时间倒退、过期、文件损坏、非法房主、错误局次、自行接管和重复扣费。统一帧[工作区测试](../../target/rejoining-v10119-restart-workspace.log) 979 通过、39 忽略，[Demo 客户端](../../target/rejoining-v10119-restart-demo.log) 325 通过、3 忽略。

**三机 GUI，原主仍在**。正式版 AppID 908660，v10119，EXE SHA-256 `9241E6E8C2D21BAAECE43386BC363B91B8F87ED9EC4658A033D59F3A861EBC68`。[首份报告](../../target/gui-unified-v10119/restart-20261221/test-v10119-restart-20261221T103333-12d457a-1/report.json)整体失败。控制器以子串匹配退出事件，把 first_process_exit 误当作 process_exit，漏关 B 第二个窗口。结算后通过原 Worker 向该 PID 补发正常关闭，未重跑对局。[补收报告](../../target/gui-unified-v10119/restart-20261221/complete-test-v10119-restart-20261221T103333-12d457a-1/report.json)与[节点日志](../../target/gui-unified-v10119/restart-20261221/complete-test-v10119-restart-20261221T103333-12d457a-1/B/worker.jsonl)另外保存。四个进程均退出 0，三端均未残留归队记录。初次回收的 41 项、补收的 42 项、构建输入 93 项 SHA-256 核对一致。

三端各买一次鞋。B 正常关闭，PID 3620 → 11728，第二次启动不带房号。读取本机 next=1469，按 Y 后从 A 获取 next=1942、摘要 `d93d1b0746e19ea0` 的快照，回到槽位 2，三人余额均为 15。A、B、C 分别执行 6204、5731、6204 帧。B 的 1469–1941 由快照覆盖，不算逐帧执行。所有两两重合输入和 World 摘要差异为零，三端在 6203 结算，终局 World 摘要 `a61532bc305d4004`，积分和名次一致。

**三机 GUI，B 缺席时换主**。[完整报告](../../target/gui-unified-v10119/restart-owner-final-20261221/test-v10119-restart-owner-20261221T103749-00ff428-1/report.json)、[控制记录](../../target/gui-unified-v10119/restart-owner-final-20261221/test-v10119-restart-owner-20261221T103749-00ff428-1/controller.jsonl)、[新主 C 日志](../../target/gui-unified-v10119/restart-owner-final-20261221/test-v10119-restart-owner-20261221T103749-00ff428-1/C/stderr.log)、[B 重启后日志](../../target/gui-unified-v10119/restart-owner-final-20261221/test-v10119-restart-owner-20261221T103749-00ff428-1/B/stderr2.log)。EXE 和 DLL 与上轮相同。控制器改为匹配完整退出事件，自动收尾通过。四个进程均退出 0，三端均清除记录，47 项证据与 93 项构建输入校验通过。

1. B 关闭窗口并重开，PID 7324 → 18684，读取 next=1401，停在主菜单。A 从 next=1678 离开，Steam 选出 C。C 从 next=1678 接任，A 以原槽位 0 向 C 归队，双方 next=1694、快照摘要 `0d004146eb84faa0`。
2. B 按 Y，确认当前房主为 C，回到槽位 2。双方 next=1955、快照摘要 `759e00053fc82079`。A、B、C 的实际执行帧数为 6188、5650、6204。A 的 1678–1693 和 B 的 1401–1954 由快照覆盖。所有重合输入和 World 摘要差异为零，无重复执行，三端 6203 结算，终局摘要、积分、名次同上轮。
3. B 用 F9 和回车连续完成两次暂停和恢复。按 C 的本地日志，各次状态变化前最后一个已执行帧依次为 2159、2160、2343、2344。第一次恢复与第二次暂停间相隔 183 帧，按 60 Hz 约 3.05 秒。三端均观察到两次暂停及两次恢复。能在恢复后立即再暂停由离线测试覆盖，实机没有尝试卡在第一帧。

两轮均通过实际 Steam GUI 进行，测试设置目录单独隔离，自动按键，关闭声音。未测试强杀或断电、跨版本归队、真人操作手感和 Demo 账号。暂不能用这些事后比对替代运行过程中发现和修复不同步。

## 2026-12-21 · 按已应用的房间规则准备

统一帧联调包的[房间兼容号](../../game-core/src/lib.rs#L181)从 10118 改为 10119，避免两种准备语义混房。下文的 10118 记录保留原版本。普通包的准备流程不变。

- **触发条件**。房主改规则后重新准备。客户端尚未收到新的 `room_cfg`，仍在按旧设置上报准备。原倒计时会重置，但旧准备仍可能启动新的 5 秒倒计时。[隔离反例](../../target/gui-unified-v10118/room-ready-20261221/observation.log)中，1 秒后取消可阻止开局，持续上报旧准备则以 77 金开局。三端执行同一套新规则，问题在于玩家按准备时看到的规则不同。三机中只观察到及时取消。
- **处理**。[房间](../../client/src/main.rs#L10043)复用 RoomState 的在场载荷，准备时附 4 字节格式标识和已应用设置串的 8 字节摘要。没有有效规则时只报在场。[房主](../../net/src/lockstep.rs#L1301)在收包前撤销旧规则的准备，依然检查实际发送者和槽位。不同摘要和独立 PlayerReady(true) 均不能算准备。取消仍有效。规则摘要不会作为游戏动作使用。判定发生在广播名单和进入倒计时之前，满员和未满员共用。不增加玩家确认、Steam 大厅键或第二次握手。
- **边界**。摘要只检查设置内容，不能证明玩家实际阅读。相同设置恢复成相同摘要，不区分先后两次编辑。房名和备注不参与。第 0 帧仍是正式开局依据。[离线回归](../../client/src/steam/timeline/opening/tests.rs)覆盖空规则、独立准备包、旧在场包、清除已缓存的准备、单端滞后 6 秒、重新准备后完整倒计时和三端开局状态。

### 10119 统一帧 · 原房主先归队，之后才有资格参与下一次接管

**游戏规则**。A 主动离开后立即按 Y 回到同一局，先作为客户端恢复原槽位。[候选房主](../../client/src/rejoin.rs#L49)排除自己。[归队校验](../../client/src/steam/timeline/opening/gui/returning.rs#L335)要求当前 Steam owner 是另一名参赛者，核对本机 SteamID、房间、原始名单、槽位和快照来源。没有新主快照时不推进本地旧进度。A 恢复后，如果下一任房主又离开，A 可以按已恢复的进度参加新一轮接管。仅重新进厅、发 ReconnectReq 或读到一条成员属性均不能给自己授予房主权限。

**接管依据**。现任 owner 仍只查 [GetLobbyOwner](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner)。[归队状态](../../client/src/steam/timeline/opening/gui/returning.rs#L8)只写在原房主自己的成员数据 `cb_rejoining` 中，不传房主编号、槽位、金币或输入。[Steam 的成员数据写入](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SetLobbyMemberData)有延迟并可能合并发送，提交日志不能证明其他人读到了中间值。

| 各端实际能核对的证据 | Steam 选出的接任者 | 其他跟随者 |
|---|---|---|
| 原房主已不在厅，或有效 Leave 与近期同人 Left → Entered 齐全 | 沿用原接管判断 | 沿用原跟随判断 |
| 原主仍在厅，只有上述两项之一，另见其本局 `v1:<match_id>` 正在归队 | 可继续校验接管 | 可继续校验跟随 |
| 同样只有一项，读到的已是 `restored:v1:<match_id>` | 不凭这条记录晋升 | 可继续校验跟随 |
| 只有成员数据、归队请求或短暂静默 | 不授权 | 不更换权威来源 |

[接管](../../client/src/steam/timeline/opening/gui/migration.rs#L44)始终检查本人和新主在厅、开局名单与本地基线。成为新主时清掉自己的旧归队状态。[跟随](../../client/src/steam/timeline/opening/recovery/loss.rs#L352)仍须核对新主的 Takeover、允许的回退范围、快照和配对 Resync。已见原主缺席、之后先见同人离开重入但成员数据还没到时，继续收包，暂不应用已到的快照。原 25 秒上限不变，未增加每帧确认。

**离线复现**。[缺少 Leave](../../target/rejoining-v10119-red.log)、[只看到已归队](../../target/rejoining-v10119-late-red.log)、[快照早于归队标记](../../target/rejoining-v10119-late-queue-red.log)各自先复现失败。[回归用例](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L159)还检查错人、错厅、错局、没有离场依据、已归队不能自行接管、恢复后再被选中。[GUI 逻辑测试](../../target/rejoining-v10119-late-green.log) 22 项通过。

**三机对照 1，先验证正在归队**。[隔离改动](../../target/gui-unified-v10119/no-leave-20261221/no-leave.patch)只拦截 A 首次离开的 P2P Leave，仍正常退出 Steam 大厅。AppID 908660，[三机报告](../../target/gui-unified-v10119/no-leave-20261221/test-v10119-no-leave-20261220T234924-568f7b3-1/report.json)通过。A 在 213 买鞋，next=448 离开，C 在升任前已收到 3 条请求。B、C 都看到 A 在厅、未收到 Leave，凭同一玩家离开重入与正在归队的记录继续。C 从 448 接任，A 恢复到 481，B 从 513 跟随，两份快照均匹配 C。A 保留 15 金，C、B 也各买一次。三端执行帧数 4153、4121、4186，共同执行的 4121 帧输入和 World 均相同，终局 4185，退出码全 0。快照跨过的帧未计入执行数。本轮早于已归队记录改动。

**三机对照 2，专测迟到的跟随者**。同样拦截 A 的 Leave，另让[跟随者忽略正在归队的中间值](../../target/gui-unified-v10119/late-notice-20261221/late.patch)。[三机报告](../../target/gui-unified-v10119/late-notice-20261221/test-v10119-late-notice-20261221T051116-2de3fe9-1/report.json)通过。A 在 210 买鞋，next=433 离开。C 看到正在归队，从 433 接任。A 以客户端恢复到 473，持有 15 金。B 的本机日志先看到同人重入，1040 ms 后读到已归队，116 ms 后以 498 的快照跟随。C 生成的快照摘要分别为 `c707b399e6f01350`、`dcdf74fe9260eb1b`，与 A、B 安装值一致。C、B 在 720、753 各买一次。A、B、C 分别执行 4146、4121、4186 帧，无重复。共同执行 4121 帧无输入或 World 差异。三端终局 4185，World 摘要 `c448e747424733fb`，分数与排名一致，均退出 0。B、C 的 stderr 在退出广播后各有一次 `PostConnectionStateMsg` IPC 断言，未观察到对本局结算的影响。

**三机对照 3，工作区构建无注入**。[相同房间流程的复测](../../target/gui-unified-v10119/rejoin-rules-20261221/test-v10119-rejoin-rules-20261221T051449-77d1b67-1/report.json)通过。三端 EXE SHA-256 为 `CCCE3E3A49E99BEA63D0A4E4CB5434E846BD21EAFA4F24CE6D085E14F718D082`。改为 1 轮后 B、C 的旧准备均已撤销，只有 B 重新准备时控制端观察 6.599 秒未开局。C 准备后开局，A 在 196 买鞋，next=438 主动离开后立即按 Y。B、C 均收到有效 Leave，看到 A 缺席后交接。C 消费最后一个待处理帧后从 438 接任。A 在本机离开日志后 623 ms 以原槽位、15 金恢复至 451，无需补请求。B 安装 499 的快照时 A 已在厅。C、B 分别在 613 和 639 买鞋，三端在 2699 结束购物、2879 进入战斗、4185 结算。A、B、C 各执行 4173、4122、4186 帧，未重复执行，共同执行的 4122 帧逐帧一致，退出码均为 0。

**验证范围**。[三轮复核](../../target/gui-unified-v10119/rejoin-review-20261221/review.json)和[独立校验脚本](../../target/gui-unified-v10119/rejoin-review-20261221/verify.py)核对每轮源码清单、包内文件与共 116 条证据摘要，逐对比较相同序号的输入和 World，并区分快照跳转与相邻帧间隔。三轮均未重现最初的约 8 秒停顿。拦截 Leave 的两轮 C 分别在接管处等待 2983 和 2982 ms，与[静默判定](../../client/src/main.rs#L189)的 3 秒相符。无注入轮 C 相邻帧最大间隔 318 ms，出现在 436 到 437。间隔均按各机本地日志计算。未确定最初失败时究竟缺失哪条证据。三轮均为同进程购物期快速归队，C 接任、B 跟随，未覆盖断网重启、战斗期二次交接。

[统一帧测试](../../target/rejoining-late-v10119-unified-ffa.log) 972 通过，[普通 Steam 测试](../../target/rejoining-late-v10119-steam.log) 950 通过，各忽略 39 项。对照中的拦截只在隔离构建中启用。

### 10119 修复前实测 · 准备通过，快速归队失败

AppID 908660。[本轮构建](../../target/gui-unified-v10119/room-ready-20261221/test-v10119-rules-confirm-20261220T233103-40e2d69-1/build-manifest.json)使用原始三机环境，没有故意暂停或拦截。三端 EXE SHA-256 为 `6BAF133FB0B6B4F0DF71DB5A6589FCBF609D6432D5DAD3B3E52EC63496D3ED1B`。[原报告](../../target/gui-unified-v10119/room-ready-20261221/test-v10119-rules-confirm-20261220T233103-40e2d69-1/report.json)整体失败。[分段复核](../../target/gui-unified-v10119/room-ready-20261221/review.json)核对 38 个文件的摘要。以下间隔均在同一台机器上计算。

| 环节 | 实测记录 |
|---|---|
| 准备 | 房主先见两人准备。改为 1 轮后，B、C 均应用新设置并撤销准备，A 再准备时看见 2 人在场、0 人准备。B 准备后，[控制端](../../target/gui-unified-v10119/room-ready-20261221/test-v10119-rules-confirm-20261220T233103-40e2d69-1/controller.jsonl)观察 6.604 秒未开局，C 准备后才进入倒计时。三端第 0 帧一致。 |
| 首次停顿 | A 在 221 买鞋。263 到 264 的本机帧日志间隔分别为 A 16 ms、B 8171 ms、C 8003 ms。两客户端各自经历一次房主静默等待后继续。A 离开前一直产帧到 467。缺少每包到达和下层队列记录，不能判为实际丢包或归因于电脑设置。 |
| 主动离开与归队 | A 离开后再次入厅，确认 owner 为 C，开始归队。记录 24 次补请求，末次在第 24.088 秒，之后回到菜单探活，未恢复。原代码的 [25 秒超时分支](../../client/src/steam/timeline/opening/gui/returning.rs#L425)只设界面提示，未记结束事件，控制器在 48 秒观察上限报错。 |
| 接管 | B、C 再次等待时分别为 next=443、444，开始时均为 `left=false`。两端见 owner=C 且 A 在厅，直到记录 A 缺席才通过接管校验。C 从 444 接任，B 取得 514 的快照。收尾时控制器依次发出关闭命令，B 随后还有一次接任记录。进程均退出 0。B、C 后续购物和本局结算未测成。 |

**已确认的等待条件**。[接管判断](../../client/src/steam/timeline/opening/recovery/loss.rs#L29)要求看到原主缺席，或者同时取得真实 Leave 与近期离开重入事件。Steam 已切换 owner 时，游戏仍可能是客户端。[离线复现](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L183)在缺少 Leave 时，连续 25 条合法归队请求也不会触发接管或回复。请求不能代替离场证据。这只能解释一种可达路径，实测中无法确定究竟缺少哪条证据，也不知道 C 是否收到请求。A/B、A/C、B/C 重叠的 443、468、1963 帧比较均无输入或 World 差异，其中部分序号跨接管分支，不能当作完整对局通过。

**当时新增观测**。[迁移判据](../../client/src/steam/timeline/opening/gui/migration.rs#L106)只在判据变化及首次收到原主的归队请求时记录，归队超时另记耗时。当时未改选举、超时或重发策略。[统一帧测试](../../target/ready-v10119-evidence-unified-ffa.log) 967 通过，[普通 Steam 测试](../../target/ready-v10119-evidence-steam.log) 950 通过，各忽略 39 项。后续对照见文首。两客户端共同停顿的来源仍需单独取证。

## 2026-12-20 · Steam GUI 统一帧联调

[构建开关](../../client/Cargo.toml)为 `unified-ffa`，本节实验使用独立兼容号 10118。使用 `cargo build --offline --locked -p client --features unified-ffa,gui --release --target-dir target/gui-unified-v10118/build`。只有 Steam 默认个人混战（模式 1，队伍数 1）从房间进入这套流程。单机、训练场和默认 Steam 包继续走原路径。联调包中的其他联机模式仍使用旧开局包，客户端不再用本地倒计时兜底。

- [开局](../../client/src/steam/timeline/opening/gui.rs)复用 HostCountdown 和 Started。房主按实际成员、准备状态和房间设置计时。客户端只凭现任房主发来的第零帧进入统一商店，按 SteamID 重新定位自己。第零帧算第一个购物帧。
- [商店](../../client/src/shop_input.rs)只提交订单，看到自己槽位的权威结果才反馈。界面和无窗口测试都调用 [FrameClock](../../client/src/steam/timeline.rs) 推进同一个 World 和 Meta。购物截止执行最后一笔后准备战场，接下来 180 帧不执行物理。战斗终止帧同时完成结算。客户端补消费旧帧不会为每个旧帧重复采样当前输入。
- [离线回归](../../client/src/steam/timeline/opening/gui/tests.rs)覆盖等待开局、60/144/240 Hz 采样、重复订单、最后一帧购买和 600 帧三份完整状态逐帧比较。额外的 `--netdiag` 仅在本地记录按帧重编码的输入和 World 哈希，不向房主报告客户端进度。

### 实际窗口验证

AppID 908660，PC-A 房主，PC-B、PC-C 客户端，独立测试目录，静音。通过 SSH 在交互会话中启动，命令只投递到本轮客户端 PID 对应的窗口。未操作 Windows 锁屏或切换前台。联调 EXE SHA-256 为 `DA1422718DA571B78C6E04A4B504645C767A529EBA7FBBE1DFCB029A89D14574`。

1. [满员三人房](../../target/gui-unified-v10118/test-v10118-unified-gui-20261220T003912-0b9385b-1/report.json)三台各买一次速度之靴，A、C、B 分别占槽 0、1、2，在 214、217、247 帧成交。1199 截止时均剩 15 金，1379 结束过渡，两端点的 World 哈希相同。2685 终局。三端 0–2685 共 2686 帧连续、输入和 World 哈希逐帧相同，三端名次相同，退出码均为 0。

2. [未满员的四人房手动开局](../../target/gui-unified-v10118/test-v10118-unified-two-20261220T004218-f33ed5a-1/report.json)三人参加，两小局。B 在购物中暂停，暂停时再次尝试购买，C 恢复。第一轮仅 C、A 在 427、428 帧成交，截止余额按槽位为 15、15、20。B 的暂停中操作没有延后扣款。2685 结算后各加 10 金，B 在第二轮 2858 帧重新下单，3585 截止时三人均剩 25 金。3765 结束过渡，5071 终局。三端 5072 帧逐帧一致，退出码均为 0。

### 同一进程的客户端归队

[离场和恢复](../../client/src/steam/timeline/opening/gui/returning.rs)保留本机已验证的开局记录和离场进度。原进程按 Y 回来，检查原大厅、当前房主和本人是否在厅，安装前复核房主未再改变。新分配的临时席位不能取代原槽位。离场不再上传本地玩家配置。恢复期间不提交购物和战斗输入，不消耗旧帧。房主按请求生成含第零帧、下一帧号、战斗起始帧、World 与 Meta 的快照。客户端只接受同一对局、同一槽位且与 Resync 配对的快照，不能回退。等待上限 25 秒。

归队联调包独立保存在 `target/gui-unified-v10118/package-return/`。EXE SHA-256 为 `EDE7CDE59BF8745D216CCE302F1C7BF4BC93D3FE1D5F5712D1718AFAB2A1862D`，前两局的原包保留在同级 `package/`。

3. [商店离开，战斗归队](../../target/gui-unified-v10118/test-v10118-unified-return-20261220T051313-24a225a-1/report.json)。B 第 257 帧买鞋，执行完 425 后回主菜单。在缺席期间，房主和 C 经过 1799 购物截止、1979 过渡结束。按 Y 归队后，B 以原槽 2 从 2154 继续，原有 15 金保留。快照字节摘要两端均为 `723ab970fbeb2a8e`。A、C 各执行 3286 帧，B 实际执行 0–425、2154–3285 共 1558 帧，缺席的 1728 帧没有计为本地执行。共同帧的输入和 World 哈希、结算记录均一致，三端退出码均为 0。三端退出日志均有 Steam IPC 断言，未观察到帧或结算差异。
4. [战斗离开，次轮商店归队](../../target/gui-unified-v10118/test-v10118-unified-round-return-20261220T051653-5c6505e-1/report.json)。B 执行完 1074 后离开，缺席首轮结算。以原槽 2 从 2251 恢复，快照字节摘要两端均为 `f6bfd708651f44de`。第二轮还剩 1335 个购物帧，三人各 30 金。B 的新订单在 2403 成交，截止时三端余额均为 30、30、25，终局为 40、40、35。A、C 各执行 5072 帧，B 实际执行 3896 帧。共同帧的输入和 World 哈希、末轮结算均相同。三端退出码均为 0。

四个目录分别保存控制器命令、节点进程记录、原始输出、判定报告和 SHA-256 清单。回收后复核了清单中全部 156 个文件。前两次使用首个联调包，后两次使用归队联调包，每次三台机器的 EXE 与 DLL 均核对过。离开使用退出菜单，不代表断网、强杀或重新启动进程。

[归队回归](../../client/src/steam/timeline/opening/gui/returning.rs)分别在 75、300、479、480、500 作为下一帧号时测试返回。验证错误房主、错误名单、等待中换主不能改写进度，并检查安装后连续执行下一帧。自动化离线结果见 `target/unified-v118-return-*-20261220131537.log`。统一帧 Steam workspace 947 通过、39 忽略，普通 Steam workspace 943 通过、39 忽略，单机客户端 167 通过、2 忽略，Demo GUI 客户端 295 通过、3 忽略。测试集合有重叠。

### 购物和战斗中的换主

[GUI 驱动](../../client/src/steam/timeline/opening/gui/migration.rs)收到原房主的 Leave 或检测到静默后暂停本机推进，保留 Steam 回调和收包。单纯静默时原房主仍在厅且恢复发包，可以在改指向前继续原链。已经收到 Leave 时不能被晚到的帧撤销。移交上限 25 秒，按本机单调时间计算。

[接管和跟随](../../client/src/steam/timeline/opening/recovery/loss.rs)共用无窗口实验的身份、名单、序号和快照验证。以 Steam 确认旧房主离厅、现任所有者仍是本局玩家为前提。新房主消化已送达且连续的帧，保持原槽位并以自己的进度继续，不等其他玩家报帧。其余人等待该房主的 Takeover，再请求带原槽位的快照和配对的 Resync。回退上限 60 帧，按本机已执行到的下一帧与接管起点计算。快照可以使落后的玩家向前恢复超过 60 帧。提示区分购买变化、已结算轮次变化和一般进度回退。

[菜单归队](../../client/src/steam/timeline/opening/gui/returning.rs)也支持原房主。旧房主按 Y 后以客户端身份连接到当前 Steam 所有者，继续使用原槽位。只能申请正常归队，没有在线接管的回退权限。日志外层的 `[host]` 和 `[client]` 来自[启动时记录的角色](../../client/src/logging.rs#L15)，判断现任房主应查看 promoted、following、restored、快照发送方和新输入的提交情况。

5. [首轮购物时离场](../../target/gui-unified-v10118/test-v10118-unified-host-20261220T053212-9815b49-1/report.json)。A 槽 0 在第 147 帧买鞋，执行完 380 离开。C 槽 1 收到离场时还差三帧，连续消费完从 381 接管。B 槽 2 执行完 217，从快照 444 继续，双方快照摘要 `c88e14d92c47c60b`。C、B 在 690、724 帧各买一次。2099 截止三人各 15 金，2279 结束过渡，3585 结算。A/B/C 各实际执行 381、3360、3586 帧。B、C 各自从发现离场到恢复约 6.08 秒、5.54 秒。构建 `package-migrate` 的 EXE SHA-256 为 `B3FF18EF11391BF081FB71DF5A54DD45B0F4EC98B268A16825EECDFB56228740`。

6. [首轮战斗时离场，次轮商店原房主归队](../../target/gui-unified-v10118/test-v10118-unified-former-20261220T053625-dfce77e-1/report.json)。B、C 在首轮购买，A 在 1318 后离开，C 从 1319 接管，B 从 1420 恢复。2385 完成首轮结算。A 从 2561 以原槽 0 归队，快照摘要 `3578e4af5b830ee5`，余额按槽为 30、25、25 金。A 在 2676 买鞋，4485 截止时三人各 25 金。5971 结束，三端最终名次、比分、World 哈希一致。A/B/C 实际执行 4730、5865、5972 帧。构建 `package-former` 的 EXE SHA-256 为 `A194B97EB5BFDDC6262FE211B195B6393D7A231DEBE37DC24BA409BA1EFE045C`。

两轮三台 PC 的 EXE、DLL 都在各自轮内一致，六个进程退出码全为 0。重新逐对比较所有共同执行帧的输入和 World 哈希，差异为 0。跨过的快照区间不计作本机执行帧。两份清单共 79 项 SHA-256 复核通过。两轮 C 接管、B 跟随，均无回退。测试用退出菜单，未断网或强杀进程。

[迁移回归](../../client/src/steam/timeline/opening/gui/migration/tests.rs)覆盖迟到的大厅更新、提前到达的接管消息、旧房主末笔订单、非零槽位继续购物、短时静默、旁观者所有权及等待计时。离线结果见 `target/unified-v118-migrate-*-20261220133951.log`。统一帧 Steam workspace 952 通过、39 忽略，普通 Steam workspace 943 通过、39 忽略，单机客户端 167 通过、2 忽略，Demo GUI 客户端 295 通过、3 忽略。测试集合有重叠。

**12 月 20 日的联调限制** 当时 GUI 未接入统一帧的进程重启归队、自动纠偏、录像和战绩提交。暂停继承与连续换主的后续进展见文首。未验证 GUI 在回退或终局同时掉线时的表现。实机比对逐帧哈希、阶段余额、恢复快照摘要和结算日志，未在 GUI 保存逐帧 Meta 全量字节。界面美术、音频和真人手感另验。

### 旧房主立即归队的交接竞态

7. [修复前，整体失败](../../target/gui-unified-v10118/test-v10118-unified-fast-return-20261220T054212-5658e1b-1/report.json)。A 第 212 帧买鞋，菜单确认离开后下一个键直接按 Y。A 本机从离场记录到恢复约 665 毫秒，槽 0 从 466 继续，余额 15 金。C 从 444 接管。B 本地最后执行 441，收到 Leave 后约 620 毫秒报 `InvalidRecovery`，返回菜单。控制器见交接失败即结束本例，未执行后续购物、结算。三个退出码均为 0 仍然判失败。原包 `package-quick` 的 EXE SHA-256 为 `F9685FB456EDBA616A7D7B09F2B8F5B4E2E9E4EFA4C6D96A346F22C092D87E44`。

[离线反例](../../client/src/steam/timeline/opening/gui/migration/tests.rs)在跟随者已核实旧房主缺席、已确定新房主之后，让旧房主在请求快照前或安装快照前重新入厅。旧判定每次都要求他不在成员列表里，误把普通归队当作授权失效。首个用例在修复前报相同错误，见 `target/unified-v118-premature-before-20261220134452285.log`。失败实机当时没有记录逐次成员视图，不能据此断定具体在哪一次查询被拒绝。

[修改](../../client/src/steam/timeline/opening/recovery/loss.rs#L332)保留首次授权的缺席检查。只有同时收到[原房主身份验证过的 Leave](../../net/src/lockstep.rs#L1964)并已看到他离厅后，才允许原房主作为普通成员再次出现。仍校验同一大厅、在厅的新房主与本人、绑定的 Steam 对端、原名单、接管序号和定向快照。仅静默、选主变化、本人或新房主离厅、错误大厅均不能使用上述例外。没有增加固定等待、改动 Steam 配置或向全员索要帧号。

8. [修复后，同一串按键](../../target/gui-unified-v10118/test-v10118-unified-fast-fixed-20261220T054640-7201bed-1/report.json)。A 在 144 帧买鞋，执行完 374 离开，约 666 毫秒后以原槽 0 从 396 恢复，保留 15 金。C 从 375 接管。[B 原始日志](../../target/gui-unified-v10118/test-v10118-unified-fast-fixed-20261220T054640-7201bed-1/B/stderr.log#L434)依次记录 `left=true`、`previous_absent=true` 和安装时的 `previous_present=true`。B 以原槽 2 从 445 恢复，C 与 B 的快照摘要均为 `aea5586581825bfb`。C、B 在 578、607 各买鞋一次。2699 截止时三人均剩 15 金，2879 过渡结束，4185 终局。三端比分、名次和最终 World 哈希一致。A/B/C 实际执行 4165、4111、4186 帧，各自退出码为 0。本轮三端 EXE 和 DLL 一致。 `package-quickfix` 目录下 EXE SHA-256 为 `1C7E5C037CD97DEE3B9DB5C4EF1C8557ACFB54FF1020F05D3421F19AB87ABEF2`。

两轮快速归队各自的 36、38 项 SHA-256 核验通过。修复版逐对核对 A/B、A/C、B/C 共同执行的 4111、4165、4111 帧，输入和 World 哈希差异均为零。A 在离场后的 21 帧和 B 安装快照跨过的 75 帧没有计作本地执行。原失败目录和报告不变。英文切换提示、迁移和归队中的实际等待秒数包含在快速归队两轮构建中，未人工核验画面。

最终离线结果见 `target/unified-v118-follow-*-20261220134918.log`。统一帧 Steam workspace 954 通过、39 忽略，普通 Steam workspace 943 通过、39 忽略，单机客户端 167 通过、2 忽略，Demo GUI 客户端 295 通过、3 忽略，均无失败。保留旧的仅凭超时不能授权、移交期间房主变化拒绝安装等回归。新增用例覆盖有离场证据的快速归队，另测未确认离场、本人或新房主离厅、所有者变化和错误大厅。

**下一项边界** 如果某端一直没有观察到原房主离厅，例如下一次刷新名单时他已经回来了，当前仍会等待，最长 25 秒。这是首道授权校验的保守限制。不能将本次已经观察到离厅的结果外推到这一情形。下一步先覆盖此顺序及暂停中交接，再决定是否需要更多来自游戏自身的交接证据。

### 快速归队更新 · 只用 Steam 查询现任房主

2026-12-20 UTC。本节记录加入归队状态前的判定，当前规则见文首。下节保留带实验字段的三轮历史对照。

- 现任房主只从 [GetLobbyOwner](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner) 取得。大厅测试已移除 `cb_match_host` 的写入、读取和等待。旧版 [cb_match_roster](../../client/src/steam.rs#L150) 的首项仍记录上次公布名单的游戏房主，仅用于防止非参赛者在该房主仍在厅时擅自转交大厅。这个保护可能因旧房主快速回厅而保守等待，不能拿它给参赛者授权。
- [成员观测](../../net-steam/src/lobby_member.rs)保留当前厅最近 64 条事件，按 SteamID 看最后两次变化。回调时间是本地分发时刻。只承认 25 秒内明确的 Left 再 Entered。组合、未知、踢出、断线或乱序都不能充当这对通知。换厅、Steam 后端断开、安装开局或恢复新权威后清空。成员数据读取区分 NULL 与空串。[大厅探活](../../net-steam/src/session.rs#L485)忽略成员属性更新。[聊天录制](STEAM_LOBBY_CHAT.md)已取消逐人自动回执，沿用房主本机选择和房间公告。公告发布失败时不建聊天轨。联调版还没有录像，不发布录制公告。
- [统一帧接管](../../client/src/steam/timeline/opening/recovery/loss.rs#L22)允许两种离场证据。第一种是成员名单确实缺少原房主。第二种是名单中他已经回来，且本机同时收到他的有效 Leave 和对应的 Steam 离开、重入事件。两条路径都要校验大厅、本人、现任 owner、开局名单和本地基线。原房主保留槽位，接任时不因在厅就自动上线。跟随者仍需有效 Takeover、快照与同序号 Resync。
- [原房主过早申请归队](../../client/src/steam/timeline/opening/gui/returning.rs#L47)会遇到另一个窗口。Steam 已交接，但接任者仍以客户端身份收包，第一条 ReconnectReq 无人处理。[离线复现](../../target/unified-early-return-red.log)后在[归队等待](../../client/src/steam/timeline/opening/gui/returning.rs#L305)中仅对已换主的场景补发请求。先校验当前大厅和已选定的房主，先收取并验证回复。仍在等待时每秒最多一次，25 秒原截止不变，不卡顿后追发，不重放操作或改写档案。房主未变时保持一次请求。

**验证范围**

1. [双机大厅实测 lockstep-20261220T162036-8fc7809b](../../target/steam-lobby-events/lockstep-20261220T162036-8fc7809b/report.json)使用 AppID 908660，A 只作控制。B 离开至再次入厅为 354.903 ms。[C 暂停回调 1800.481 ms](../../target/steam-lobby-events/lockstep-20261220T162036-8fc7809b/C/events.jsonl#L15)，第 261 次分发里依次处理 Left、Entered，间隔 21 微秒。首次读名单 B 已在场，正式成员观测返回 true。两端仅凭 Steam 一致确认 C，退出码均为 0。核验 48 份源码快照和两端 EXE、DLL 与该轮 manifest 的摘要一致。本轮在归队等待调整前执行，仅测大厅，未执行游戏接管或归队快照。
2. [离线迁移反例](../../target/unified-rapid-red.log)修复后通过，[归队请求早到与限频回归](../../client/src/steam/timeline/opening/gui/returning.rs#L47)通过。最后[统一帧 workspace](../../target/return-verified-20261220T162036-ws.log) 963 通过、39 忽略，[GUI 构建检查](../../target/return-verified-20261220T162036-gui.log)通过。普通 Steam workspace 在统一帧归队等待调整前 947 通过、39 忽略。报告器离线测试 15 项通过，三轮历史大厅观测重新只读判定仍为一次失败、两次通过。
3. [正常三机窗口](../../target/gui-unified-v10118/rapid-20261221/test-v10118-rapid-owner-20261220T163150-eee0b6c-1/report.json)中，A 购买后离开并立即按 Y，B、C 都观察到缺席。C 在 next=335 接任，A 从 353 恢复到槽 0，仍有 15 金，B 从 396 继续。A 未补请求。三端共同执行 4118 帧，输入与 World 哈希一致，退出码均为 0。A 退出时出现 IPC 断言。
4. **两端错过缺席的窗口**。[隔离副本](../../target/gui-unified-v10118/late-owner-20261221/stall.patch)仅在 B、C 收到有效离场后暂停界面处理约 1.8 秒。[第一次](../../target/gui-unified-v10118/late-owner-20261221/test-v10118-rapid-stall-20261220T231826-d1340c2-1/report.json)脚本过早按准备，B、C 应用新设置时都撤销了准备，未开局，未测到迁移。控制器收尾时 A 退出码 1，原因未确定。B、C 退出码 0。[第二次](../../target/gui-unified-v10118/late-owner-20261221/test-v10118-late-rules-20261220T232054-9cc9474-1/report.json)使用同一构建，等双方应用设置才按准备。B、C 均记录 `leave_and_return`。A 等待 1.015 秒后补一次请求，恢复到原槽 0，保留 15 金。C 接任与 A 恢复的 next=356 和摘要完全一致。B 从 431 恢复。三端均执行到 4185，退出码为 0。
5. **保留原报告的失败**。第二次仅 `second_snapshot` 为 false。原脚本要求 A 恢复必有一次新序列化，遗漏[接管时缓存的快照](../../net/src/lockstep.rs#L730)已在[当前基线](../../net/src/lockstep.rs#L1494)的情况。[独立复核](../../target/gui-unified-v10118/late-owner-20261221/recheck.json)按新房主、帧号和完整摘要分别核对 A、B。A 匹配接管缓存，B 匹配新快照。两个客户端共同执行 4105 帧，各对端重叠帧均无重复、无输入或 World 差异。不能由日志断言首个归队请求一定丢失。真实断网、非参赛者代管和连续交接另行验证。

### Steam 成员回调与快速归队的双机对照（历史）

2026-12-20 UTC，PC-A 正在运行其他游戏，只作控制端。AppID 908660，PC-B 建厅、主动离开并请求一次归队，PC-C 自动成为 Steam owner。每轮使用独立大厅。三轮均只观察大厅，未启动统一帧、游戏房主接管、快照恢复或战斗。代码位于[测试入口](../../client/src/steam/timeline/opening/trial/live/lobby_events.rs)及[独立报告器](../../tools/steam-lobby-events-report.py)。正式迁移行为未改。

| 场景 | B 离开至再次进厅 | C 的证据 | B / C 进程退出码 |
| --- | --- | --- | --- |
| [原成员读取方式](../../target/steam-lobby-events/lockstep-20261220T155933-2c23cf83/report.json) | 360.188 ms | 当选并写入提示后异常退出，回调未记录 | 101 / -1073741819 |
| [空值保护，持续分发](../../target/steam-lobby-events/lockstep-20261220T160212-1d0543e7/report.json) | 358.085 ms | 428 次循环未读成员列表，记录一次空指针及 Left、Entered，相隔 78.363 ms | 0 / 0 |
| [空值保护，暂停分发](../../target/steam-lobby-events/lockstep-20261220T160501-db0343cd/report.json) | 388.715 ms | 暂停 1800.285 ms 后，同一次分发 262 内先 Left 再 Entered，第一次读名单时 B 已在厅 | 0 / 0 |

所有间隔均来自同一节点单调时钟。[C 的原始记录](../../target/steam-lobby-events/lockstep-20261220T160501-db0343cd/C/events.jsonl#L15)中两次回调相隔 32 微秒，表示应用处理积压通知的间隔。两轮对照均由 C 在发现自己成为 owner 后写入测试字段 `cb_match_host`。B 重新入厅后首次读到 Steam owner 为 C、提示仍为 B，再到两者同为 C，本地两次观测分别相隔 [289.181 ms](../../target/steam-lobby-events/lockstep-20261220T160212-1d0543e7/B/events.jsonl#L16) 和 [1439.188 ms](../../target/steam-lobby-events/lockstep-20261220T160501-db0343cd/B/events.jsonl#L16)。其中包含 C 尚未写入的可能时间，不能用作单向延迟。两轮最终核对同一大厅、原固定名单、运行标识和 playing 状态。各轮各自的 45 项源码快照、双端 EXE 和 DLL 与该轮 manifest 摘要一致，轮间改了测试构建。

**首次异常。** [Windows Application 1000 原文](../../target/steam-lobby-events/evidence-2c23cf83/PC-C-application-1000.xml)记录号 14541，PID 18992，模块 ucrtbase.dll，偏移 0xed921，异常 0xc0000005。B 已回厅，等待 Release 期间收到控制器停止信号而退出。两端都没有 result.json。[Valve GetLobbyMemberData](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyMemberData) 对已离厅用户允许返回 NULL，未设置字段则返回空串。steamworks 0.13.1 的 src/matchmaking.rs 220–238 直接调用 CStr::from_ptr。带空值保护的对照在[同一读取点](../../target/steam-lobby-events/lockstep-20261220T160212-1d0543e7/C/events.jsonl#L17)确实记录到 NULL。首轮没有调用栈，不能断言崩溃精确指令或归因于 Steam。另有[旧开局路径](../../client/src/main.rs#L8230)在[录像聊天知情检查](../../client/src/steam.rs#L1040)使用同一封装，[对局玩家名单](../../net/src/lockstep.rs#L449)可能与在厅名单不同。正式游戏未触发复现。建议优先封装可空读取，确认缺失时停用该局聊天轨，保留游戏与普通录像。

**实现取舍。** [Valve 大厅实践](https://partner.steamgames.com/doc/features/multiplayer/matchmaking)建议低频更新、优先保留用于检索的数据，并可在入厅前查询元数据。建议让 `room_state` 服务搜房，保留 `room_cfg` 用于规则展示。独立的主持人提示仅在有归队用途时才引入。采用 [LobbyChatUpdate](https://partner.steamgames.com/doc/api/ISteamMatchmaking#LobbyChatUpdate_t) 保留离厅事件，[GetLobbyOwner](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner) 核实当前 owner。把 [LobbyDataUpdate](https://partner.steamgames.com/doc/api/ISteamMatchmaking#LobbyDataUpdate_t) 中的房间与成员变更分开处理。不能用回调、成员属性缺失或公开字段单独批准接管。

[新增离线反例](../../client/src/steam/timeline/opening/gui/migration/tests.rs#L99)中跟随者收到 Leave 和合法新房主的 Takeover，但从未看到原房主缺席，连续 1500 次轮询仍等待。[现有授权入口](../../client/src/steam/timeline/opening/gui/migration.rs#L62)及[恢复校验](../../client/src/steam/timeline/opening/recovery/loss.rs#L21)都要检查。后续先限主动退出。在当前大厅、本局、当前主持期间记录原房主 Left，随后 Entered 不抹掉这条事实。结合已验证的 Leave、Steam 现任 owner、冻结槽位和快照校验。换局、移交完成或本人离厅即失效，不能跨任期复用。测试实际断网、错厅、迟到事件、连续换主以及第三名跟随者前，保留原有保守路径。0.13.1 的 LobbyChatUpdate 转换按单值匹配，Valve 定义为位掩码，接入正式版前还应处理组合或未知位。

复测时在 rust_remake 中使用 PowerShell，传入 PC-B、PC-C 实际账号对应的 SteamID 字符串数组。省略 `-LobbyStall` 为持续分发，加入该开关则只暂停第二个测试进程的回调循环一次。三机时去掉 `-RemotePair`，按 A、B、C 顺序传三个 ID，第三端每次分发后读名单。

```powershell
.\tools\steam-phase1.ps1 -UnifiedShop -RemotePair -SteamIds $ids -Rounds 1 -FaultMode lobby-events -AuthMode auth-gate-only -OutputRoot target/steam-lobby-events -LobbyStall
```

## 2026-12-20 · 商店共用命令，缺席期间换主后归队

### 玩家实际能遇到的问题

[学习期更新](../../client/src/main.rs#L7903)先处理键盘，再分派上一张画面登记的鼠标点击。原来「购买所选技能」按钮只存了动作名。若回车已买下技能，同一轮更新中的点击会重新查看档案，可能把原来的购买解释成升一级。精通可能多买一级，形态可能切回去。物品原本已有同次更新的买卖保护。

[正式界面](../../client/src/shop_input.rs)现在用同一套方法生成鼠标和键盘订单。点击保留绘制时的本地玩家、目标小局、技能和原等级、原突破次数、具体物品档位或目标形态。[执行规则](../../game-core/src/shop.rs)在实际生效时核验并扣款。玩家身份不随订单上网，网络槽位仍由锁步层绑定。退回菜单时丢弃旧点击区。下一次看到更新后的按钮仍可继续升级，无额外冷却。卖出后再购买同一件物品仍合法，不承诺对无限期重放去重。

- [鼠标与键盘回归](../../client/src/shop_input/tests.rs)覆盖从首次学习、逐级升级到突破，重复形态和四种精通，错误玩家、战斗期和下一轮旧订单。使用真实点击区和档案逻辑，未操作桌面。
- [两种执行路径对照](../../client/src/steam/timeline/tests.rs#L26)让非房主按相同顺序购物。一边更新本地预览，一边编解码后通过统一帧执行。逐操作核对档案及拒绝原因，购物截止后比较 World 和 Meta 的完整序列化字节。预览期间两边的 World 允许不同。
- [离厅归队](../../client/src/steam/timeline/opening/recovery.rs#L13)保留已验证的第零帧和本地进度。重新入厅后按原名单恢复槽位，请求前和安装快照前都查大厅、现任房主和双方在厅状态。仅接受新房主发给自己的匹配快照和 Resync，普通归队不能取得回退权限。在线迁移继续使用接管通知，缺席玩家无需等一条从未发给他的通知。

### 三机无窗口实测

AppID 908660，A/B/C 为物理机器，玩家槽位依次为 0/2/1，比分按槽位排列。表中运行 ID 都要加前缀 `lockstep-`。原始目录为 `target/steam-unified-shop/<运行 ID>/`，目录名用 UTC。各轮在开发分支 `12a8155` 加未提交修改上构建，实际版本以各自的 `manifest.json`、`executed-sources/` 和三端 `artifacts.json` 为准。

| 运行 ID 后缀 | 实验 | 实际执行帧数 A/B/C | 关键观察 |
|---|---|---|---|
| 20261217T231643-ac1819ea | 12 月 18 日，接入共用按钮前，两轮离厅归队 | 3079 / 3374 / 2941 | PASS。B 从 2113 独自接管，A、C 分别从 2408、2426 继续，2415、2431 发生首次归队移动。平局 |
| 20261220T000751-affe3cb4 | 三轮连续交接 A → B → C → A | 5004 / 5004 / 5004 | PASS。交接后的首帧为 2108、3253、3853。三端 0–5003 的输入及 World、Meta 一致。C 最多积压 60 帧。最终 0、2、1 |
| 20261220T001146-9982ef40 | 两轮，C 离厅后 A 买靴子并离厅，B 接管 | 3068 / 3364 / 2931 | PASS。C 缺席 [1983,2416)，A 缺席 [2103,2399)。第 2102 帧交易保留，A 剩 31 金。第二轮第 2283 帧开战，A、C 归队后分别在 2405、2420 产生原槽移动。最终 0、1、1 平局 |

[离厅脚本](../../client/src/steam/timeline/opening/trial/live/absent.rs)实际退出再加入同一 Steam 大厅，进程保留。B 独自在厅时由 Steam 转交所有权，没有给 A、C 预发交接。报告器用两份 `recovered.bin` 分别对照 B 恢复点前一帧的完整状态，核验缺席期间无该槽移动、恢复后的正确方向以及实际执行的共同帧。没有把缺席区间算成本地已执行。未覆盖进程重启、硬断网、实际 GUI 按键或每种规则模式。

三轮均核对同轮三机 EXE、DLL、逐帧日志和终局快照哈希，进程均退出 0。12 月 20 日两轮各 39 份源码快照哈希相同，两次构建的 EXE 哈希不同。连续换主轮 A 的 stderr 仍有一组 IPC 断言，未观察到相应的帧分歧。无窗口输入使用正式商店的订单生成方法，同时保留脚本专门发送的过期和重复请求。

复测用下方控制器参数，三轮选 `-ScheduledRounds 3 -FaultMode handoff-chain`，两轮选 `-ScheduledRounds 2 -FaultMode rejoin-after-loss`。两种均以 6000 帧为上限。离厅实验明确要求 C 占 1 号槽、B 占 2 号槽，方便独立核对相反方向的移动。

### 构建与验收边界

- 12 月 20 日从当前源码重建后，Steam workspace 943 通过、39 忽略，含统一帧 71 通过、1 个需控制器启动的实机入口。默认客户端 167 通过、2 忽略，Demo GUI 295 通过、3 忽略。测试集合有重叠。日志在 `target/unified-v118-verified-*-20261220081205533.log`。三种配置的编译检查见 `target/unified-v118-variants-20261220081059915.log`。
- 报告器 15 个单测通过，两份 PowerShell 脚本语法通过。只读复核 12 月 14–19 日已存的 19 份报告，17 份成功及 2 份失败均保持原结果。对最新离厅实验单独篡改 14 个内存副本，包括错房主、错游标、坏快照、逐帧数据与退出码，全部被拒。仅改退出码时仍正确保留帧一致结论。
- 首次默认配置检查误用旧审查副本的 Cargo 依赖清单，缺少 `shop.rs`。更新 crate 根文件时间戳没有解决，文件内容哈希未变。将确实指向 `repo-review-ce5855e-v118/source*` 的 9 份调试依赖记录单独备份到 `target/unified-v118-cargo-dep-backup-20261220081055640/` 后重建。以后审查副本应有独立的 `--target-dir`，不能借用主工作区构建目录。
- 当前 GUI 仍本地扣款、截止后通过 `NetCfgSync` 同步。接入统一帧时，Steam FFA 要切成只提交订单，权威帧到达后再更新档案及反馈。保留本地单机路径。尚未生成或上传发布候选包。

## v118 固定轮数，末轮同分直接结算

- [正式结算](../../game-core/src/meta.rs#L813)不再按比分更改房间轮数，死亡竞赛达到目标分仍提前结束。单轮胜者、计分和奖励不变。整场最高分多人并列时[显示平局](../../client/src/main.rs#L6696)，含全零分。同分共享名次，最佳单轮名次只决定同分行的顺序。没有增加战斗收尾时间或确认消息。
- 正常对局仍应逐帧一致。只在整场末尾换主、各自确实完成结算时容许结果不同。[双包缺失测试](../../client/src/steam/timeline/opening/trial/migration/loss/final_tick.rs#L113)中，A、C 已看到 2 比 0。B 未收到最后一帧和终局快照，接管后算出 1 比 1。两边都停在第二轮，不再开店。若 B 重算后仍有人在战斗，固定轮数本身不能使该帧触发结算。
- [统一帧实验的恢复](../../client/src/steam/timeline/opening/recovery.rs#L135)要求配置与开局一致。已结束的本地结果不能被替换。旧终帧副本实验单独保留，不作为正式对局的前置条件。旧测试名 `handoff-overtime` 只在读取历史报告时识别。新测试 `handoff-shop3` 从开局约定三轮。
- [两轮及三轮对照](../../client/src/steam/timeline/tests.rs#L368)使用相同前两轮，在第 2943 帧完成后同为 0、1、1。两轮局直接结束，三轮局进入原定第三轮，累计 4520 帧后以 0、2、1 结束。帧数为累计数量。[录像回归](../../client/src/replay.rs#L350)覆盖两轮打平的录制与复算。

### 2026-12-17 · 三机统一帧、连续换主与归队

**玩家槽位在开局固定，当前房主会变化。** 旧实验把开局的 0 号槽当成以后每次交接的旧房主。离线复现了两种后果。A 交给 B 后，B 无法再次交接；若 B 离厅，仍在线的 A 会让接管被误拒。[开局记录](../../client/src/steam/timeline/opening.rs#L17)继续提供固定名单。[协商交接](../../client/src/steam/timeline/opening/handoff.rs#L52)和[失联接管](../../client/src/steam/timeline/opening/recovery/loss.rs#L34)从切换前的锁步对象识别现任房主，另查真实大厅所有者。安装恢复点时再次检查刚离开的房主仍然缺席。没有增加全员确认或逐帧等待。

另有一处仅影响实验的调用错误。[无窗口驱动](../../client/src/steam/timeline/opening/trial/live.rs)曾固定传 A 给归队校验和在线名单查询。现在归队前核实大厅所有者与锁步连接一致，房主用自己的真实身份生成在线名单。[原房主归队回归](../../client/src/steam/timeline/opening/trial/migration.rs)分别由 1、2 号槽接管，0 号槽离开超过帧缓存后恢复，再下单只扣自己的钱。原主已离厅后使用的旧终局通知仍限开局房主，不向任意接任者放宽。

以下每行是一次独立实验。AppID 908660，物理 A/B/C 对应槽位 0/2/1，比分按槽位排列。执行帧数按机器排列，seq 从 0 开始。运行目录为 `target/steam-unified-shop/lockstep-20261217T<后缀>/`。控制器、实际源码和哈希见各目录的 `manifest.json`、`executed-sources/` 和各端 `artifacts.json`。三个节点在同一轮内使用相同 EXE/DLL，不同轮次有增量构建。

| 运行后缀 | 场景 | A/B/C 实际执行帧数 | 核验结果 |
|---|---|---|---|
| 070405-a61ccc4c | 三轮对照 | 5008 / 5008 / 5008 | PASS。第二轮 0、1、1，按开局约定继续第三轮，最终 0、2、1 |
| 070838-194004f7 | 两轮，C 错过购物截止 | 3246 / 3246 / 3120 | PASS。跳过本地未执行区间 [2062,2188)，从快照取得 A 在 seq 2106 购买的升级，战斗尚未开始。0、1、1 平局 |
| 112459-d7b88397 | 三轮，A → B → C → A | 5011 / 5011 / 5011 | PASS。新主首帧分别为 2113、3258、3858。C 首次交接本地等待约 1.23 秒，最多积压 58 帧，最终全程逐帧一致 |
| 113041-26ba2b67 | A 交给 B 后，B 不交接离厅 | 600 / 300 / 598 | PASS。仅测首轮商店至战斗 120 帧。B 从 120 接手，A 从 299 接回。C 丢弃已应用的旧 299，金币 55 → 60，从 302 继续 |
| 113409-89e12932 | 两轮，C 跨开战归队 | 3270 / 3270 / 3143 | PASS。C 离开时下一帧 2221，战斗从 2311 开始，恢复至 2347 帧结束后的状态，随后 0、1、1 平局 |
| 114052-8a303db9 | 两轮，A 交给 B，A 作为客户端跨开战归队 | 3161 / 3287 / 3287 | PASS。B 从 2108 接手，A 缺席 [2198,2324)，按 B 的快照恢复。第二轮从 2288 开战，A 缺席期间 0 号槽保持空闲，2328 帧三端均执行 A 的移动，0、1、1 平局 |

**判定边界**。[报告器](../../tools/steam-unified-report.py)独立比较输入、World 与 Meta。归队用接收端 `recovered.bin` 对照房主 `frames.bin` 中恢复前一帧的开局、状态和游标，空缺期间不虚报本地执行。回退实验保留旧分支，分别核对共同前缀、被替换交易、恢复点和后续帧。该场特意在 SDK 发送前仅拦截 B → A 的 299，指定 A 接任后让 B 离厅，未强杀进程、未断网。其余归队使用 Leave 和 ReconnectReq，保留进程与 Steam 大厅。所有场景限[测试入口](../../client/src/steam.rs#L32)，尚未覆盖 GUI 操作、缺席期间发生换主或进程重启后归队。

六场的 18 个进程退出码均为 0，五场完整对局的三端终局快照分别一致。第一场 A、第三场 A/B 的 stderr 仍有 `Invalid pipe handle` 和 `PostConnectionStateMsg`，本轮没有查明来源，也没有观察到对应的状态分歧。每场 36 份源码快照、三端程序、DLL、逐帧文件及适用的终局文件均复核了 SHA-256。

**复测入口**。[控制器](../../tools/steam-phase1.ps1)使用 `-UnifiedShop -Rounds 1 -AuthMode auth-gate-only -TimeoutSeconds 260` 和物理 A/B/C 顺序的 `-SteamIds`。完整对局设 `-LockstepFrames 6000` 为上限，`-ScheduledRounds 2` 或 `3` 控制游戏轮数。表中依次为 `-FaultMode none`、`leave-c-shop2`、`handoff-chain`、`loss-successor`、`leave-c-kickoff2`、`handoff-rejoin`。其中 `loss-successor` 只使用 `-LockstepFrames 600` 并省略 `-ScheduledRounds`。首场由当时的固定三轮入口执行。

**离线校验**。Steam workspace 937 通过、0 失败、39 忽略，含统一帧 68 通过、1 个显式启动的实机入口忽略。[报告器测试](../../tools/test_steam_unified_report.py)14 通过。在内存中复核 12 月 14 日至 17 日的报告，16 份 PASS、2 份 FAIL 均维持原结论。另对实测副本做 13 次单项篡改，包含错误的归队房主、错误轮数、缺失交接、坏快照、退出异常等，均被拒绝，未重写原报告。

## 客户端接入范围及历史实验

**最新策略见上方 v118 记录**。下文「有限回退和整场结果」保留当时的边界推演和反例。统一帧实验与现有界面的迁移判断分开验证。

- **已接入 Steam 客户端**。[Host 产帧](../../client/src/main.rs#L8274)在结算前采样 World 哈希。结算和记录终帧后，由 [Checkpoint](../../client/src/steam/checkpoint.rs#L17) 一次发布恢复点。小局终帧撞上第 900 帧广播时，旧版发出 Fighting，房主却已进入 Learning。整场结束撞上广播时，旧版发出两份。新路径在这两种情况下都只广播已结算的一份。
- **接管和归队**。[恢复校验](../../client/src/steam.rs#L30) 依据序号、轮次、已结算名次和阶段拒绝同轮回退。[接管选择](../../client/src/steam.rs#L222) 同时检查选主前保留的候选和原房主晚到的缓存。若已有有效的结算结果，拒绝同序号的旧战斗快照。保留同序号后续购物更新，不让底层再次选择被拒绝的缓存。
- **独立购物指令已接入界面和实验帧**。[ShopCommand](../../game-core/src/shop.rs#L38) 只更新档案。统一帧下房主按实际发件人校验槽位，按当前阶段检查目标轮次，帧生效时各端独立判价。界面切换至统一帧后仍要保证一次按键只入帧一次，购物指令不能当作持续按住的输入。
- **验证范围**。[终帧和接管回归](../../client/src/steam/checkpoint.rs#L215) 覆盖真实编解码、周期边界、晚到交易和缺终帧恢复。900 + 783 帧的离线 FFA 在 B 或 C 接管后均为 0、1、1，v118 直接平局。[购物测试](../../game-core/src/shop/tests.rs) 覆盖重复、余额、上限、变卖、形态、跨轮和档案恢复。尚未复测 GUI 三机换主、录像跨主续接或新旧版本混连。

### 2026-12-13 · 开局规则和连续帧

**已接入 Steam 客户端，尚未进行三机实测**

- [房间草稿](../../client/src/steam/room_edit.rs#L54)只给未锁定的本房房主。进入编辑才撤销房主的准备。非房主查看和最后两秒锁定期查看都不改准备。Esc 和不保存只丢弃草稿，O 和保存还会检查本端房主角色及房间。只读页在换主后要重新打开才能编辑。[关闭和发布入口](../../client/src/main.rs#L10478)不再恢复过期规则。
- [进房读取](../../client/src/main.rs#L11015)清空前房的已读记录。整串缺失或无法解析时从本房单项与默认值构造临时值。[收到完整设置](../../client/src/main.rs#L9906)时同步本地规则和旧界面字段，撤销基于旧值的准备。临时值不能证明全员持有同一规则。本批未加入开局授权或 Steam 元数据写入确认。
- [6 项状态测试](../../client/src/steam/room_edit.rs#L99)覆盖查看期间改值、保存与放弃、角色和房间变化、锁定边界、迟到的首份规则和首轮金币与时长。测试通过真实设置串和首购初始化检查 77 金与 15 秒。按键和鼠标入口另有源码结构检查，尚未通过窗口实测。

**统一帧的离线验证范围**

- [Timeline](../../client/src/steam/timeline.rs#L108)在首购时调用[共用初始化函数](../../client/src/main.rs#L556)，开战时复用 World 并按原有规则重置。购物和过渡期间都持续产帧，不推进战斗物理。5 秒首购的前 300 帧中，新网络原型将第 0 帧用于开局，1–299 可承载交易，300–479 冻结，480 首次推进战斗。后续购物和加赛继续同一序列。正式 v116 仍走原有商店流程。
- [7 项阶段测试](../../client/src/steam/timeline/tests.rs)覆盖截止、越轮输入、重复与缺帧、错配恢复、加赛等。三人连续 4,520 帧，前两轮比分 0、1、1，加赛后 0、2、1。恢复后核对 World 和 Meta。这组测试直接传入有类型的指令。后面的收发测试另行覆盖字节编解码。
- [3 项内存传输测试](../../client/src/steam/timeline/tests/lockstep.rs#L203)用正式 HostLockstep 和 ClientLockstep 发送统一开局帧，再发送购物、空闲和移动输入。C 在购物截止或开战时停顿 120 帧，A/B 未等 C。模拟每秒更新 60、144、240 次，三端最终进度均为 600。另测 C 缺 299 且重复收到 300，缓存内能正式补帧。超过 60 帧缓存时，由测试显式发起归队，按快照和 Resync 恢复到 361。请求分别为 299 和 361。未验证自动触发归队。
- [第二轮反例](../../client/src/steam/timeline/tests.rs#L315)中，前一轮多一帧空闲，下一轮重置后两端的 World、Meta 序列化结果和 next_seq 完全相同，一个已开战，另一个还剩一帧过渡。恢复点需要本轮首个物理帧号 battle_seq 或等价信息。首轮可以从固定时长推算，此后不能只靠 next_seq 推算。现已在实验恢复点中携带这两个值，正式 v116 快照不变，无需各端上报已消费帧号。

### 2026-12-13 · 第 0 帧确定开局

**只在新路径验证。** 用抽取的旧倒计时判断和正式内存收发复现了四类失败。其中房主在剩 2.05 秒取消，B 延后 6 次更新才收到，旧逻辑在第 299 次更新（从 0 计）让 B 独自进入商店。控制流还会将持续静默当成开局、保留失去资格的倒计时、把离场占位输入算作在场。这些作为新路径的验收条件。正式 v116 的 [StartConfig 本地兜底](../../client/src/main.rs#L10016)尚在，未为其新增补发或快照拼接。

- [房主检查](../../net/src/lockstep.rs#L1562)要求原始槽、绑定的 SteamID、实际发件人、在场输入和准备均匹配。掉线占位不能入选。[倒计时](../../client/src/steam/timeline/opening.rs#L74)绑定本次房间、固定名单、规则和种子。其间换人、撤销准备或改规则使旧倒计时失效。不满员时需房主重新确认。
- [首帧](../../client/src/steam/timeline/opening.rs#L29)只含房主槽 0 的一条开局记录。它沿用 Frame 外层和[广播与历史缓存](../../net/src/lockstep.rs#L1639)，首轮实测用 CBO1，归队实验用 CBO2。后者含 Lobby ID、seed、按槽位排序的 SteamID、场次 ID 和既有规则串。客户端通过 [ClientLockstep](../../client/src/steam/timeline/opening.rs#L144) 按序取出。房主也按已提交字节创建世界。只按固定名单确定本端槽位，不凭本地倒数或旧 StartConfig 创建 World。
- [开局回归](../../client/src/steam/timeline/opening/tests.rs)共 10 项。C 漏收第 0 帧后，A/B 先推进到下一帧。C 见到第 1 帧时请求一次 ReqFrame(0)，恢复后旧包重到未重复发金。另测同槽换人、手动倒数改规则、假房主、错误房间、旧主、暂停和开局前残留动作。已有三组 600 帧追帧与恢复测试也从网络第 0 帧开始。
- **边界**。正式客户端没有启用，发布须隔离协议版本。实测按真实 Lobby owner、成员和预期 SteamID 校验三人固定名单，尚未测试开局时真实成员变更。规则绑定防止倒计时沿用旧规则，尚未证明每个玩家都看过最新规则。还需要验证第 0 帧超出历史缓存、同房重开时的旧帧隔离，以及无效开局后的恢复策略。没有新增每帧确认。

### 2026-12-14 · 购物指令进入连续权威帧

- [统一载荷](../../net/src/unified.rs)沿用 Input 上行和 Frame 下行。空闲沿用默认输入。购物为 14 字节，含标记、动作、目标购物轮、技能或物品等对象 ID 和该动作的原等级、原次数或目标形态。战斗输入带轮次。不传槽位副本、结算价格或独立操作号。
- [HostLockstep](../../net/src/lockstep.rs#L57)在统一开局后才启用分阶段输入。每名玩家按到达顺序最多存 64 个购物动作，每帧至多取一个，溢出保留先到的动作并输出警告。空闲和 RoomState 不覆盖购物。切阶段时丢弃尚未提交的动作，保留已提交帧的补发历史。截止以实际编入的帧为准，最后一帧同时提交两笔操作只能成交第一笔。跨轮迟到的战斗和交易输入在房主侧过滤。
- [共同消费](../../client/src/steam/timeline.rs#L127)先验证整帧槽位和编码，再逐槽应用。无效报价不扣款，其他槽位照常生效。原等级只能防止过期报价成交，不能防御“卖出后重放旧买单”。单次提交仍依赖输入源只发一次与同一权威帧只消费一次。新 UI 接入前要单独验证按住、键盘自动重复、鼠标双击和网络等待。
- [试验用例](../../client/src/steam/timeline/opening/trial.rs)在内存收发和[三机实测](../../client/src/steam/timeline/opening/trial/live.rs)复用。每机只产生本槽操作。真实 Steam 通过独立测试入口运行，不开窗口，不写正式战绩。优先检查第 3 帧拒绝重复报价、第 299 帧只买不卖、第 300 帧不再扣款、过渡 180 帧、第 480 帧开始物理。补帧及超历史缓存恢复只在内存测试中覆盖。
- [控制脚本](../../tools/steam-phase1.ps1)使用 `-UnifiedShop -SteamIds $ids -Rounds 1 -AuthMode auth-gate-only -TimeoutSeconds 260`，另指定 `-LockstepFrames 600` 跑首购基线，或 `-LockstepFrames 6000` 跑到自然终局，后者只将 6000 作为失败上限。账号数组按物理 A/B/C，游戏槽位 0 为 A，其余按 SteamID 升序。Worker 使用 SHA-256 验证 EXE 和 DLL。测试必须显式启动，常规 cargo test 跳过。
- 证据在 `target/steam-unified-shop/<run_id>/`。每端 `frames.bin` 逐帧保存 seq、开战帧号、各槽实际输入字节和消费后的完整 World + Meta 序列化字节。[独立报告器](../../tools/steam-unified-report.py)逐帧比较并核对购物顺序、资金、轮胜和终局，将进程或回收错误单列。SDK 警告保存在 stderr。未更改正式状态哈希或增加帧号上报。

| 运行 ID | 观察 |
|---|---|
| `lockstep-20261213T145410-a7b55e94` | 启动失败。A 后台 PowerShell 缺 Get-FileHash，Worker 返回 125，未启动游戏。B/C 达成认证后等建房，被控制器停止。无对局。 |
| `lockstep-20261213T145558-5a04452d` | 改用 Windows PowerShell 启动。三端 0–599 的输入、World、Meta 一致。B 槽 2、C 槽 1，均无补帧。退出码全 0，A 的 stderr 留有两条 IPC 提示。 |
| `lockstep-20261213T235451-f0f17a36` | Worker 改用 .NET 读取 SHA-256。三端 0–4998 逐帧一致，正常终局，无补帧，退出码全 0。A、B 的 stderr 各有两条 IPC 提示。 |

**完整 FFA 实测记录**。物理 PC-A/B/C 分别对应槽位 0/2/1。下表按槽位 0/1/2 排列。测试让两人移动到岩浆，未直接改生命、胜负或金币。配置为两轮，第二轮结算后游戏增加一轮。最后一帧的胜者是槽 1，对应 PC-C。

| 小局 | 最后购物帧 | 首次物理帧 | 结算帧 | 购物后金币 | 结算后金币 | 累计分数 |
|---|---:|---:|---:|---|---|---|
| 1 | 299 | 480 | 1506 | 26 / 49 / 46 | 36 / 59 / 56 | 0 / 1 / 0 |
| 2 | 2106 | 2287 | 3245 | 31 / 67 / 51 | 41 / 77 / 61 | 0 / 1 / 1 |
| 加赛 | 3845 | 4026 | 4998 | 49 / 72 / 56 | 59 / 82 / 66 | 0 / 2 / 1 |

在本地下一帧为 1527 和 3266 时，每端连发上轮、当轮两条内容相同的买卖指令，只有当轮入帧。B 入帧序号 1534、3275，C 为 1531、3271。提交时本地下一帧到实际入帧相差 4–9 帧，包含本地进度差及调度，不能当成单向延迟或上限。B 在 2297、C 在 4036 分别再发一次上一轮移动，未进入新一轮权威帧。

三份完整记录各 34,719,942 字节，SHA-256 均为 `0ee3168c2a2f764dd4902add7cac84df337a3f294db3c0e3afbb85804a94bc4c`。只在读入内存后模拟末字节变化、截断、退出非零，报告器分别定位末帧差异、缺失和独立控制失败。这轮未覆盖正式 GUI 点击、实机换主、跨轮快照归队或断线重传。实测没有人为丢包。

### 2026-12-14 · 同一房主，第二轮跨购物截止归队

- [开局](../../client/src/steam/timeline/opening.rs)升级为 CBO2。测试用运行 ID 的随机后缀区分同房同名单、相同规则和种子的不同开局。[恢复载荷](../../client/src/steam/timeline/opening/recovery.rs)使用 CBU1，含下一帧号、首个战斗帧号、完整开局记录、World 与 Meta。正式 v116 的开局和快照格式不变。
- 房主收到已授权的 ReconnectReq 时，按已应用到的下一帧按需生成恢复点。[客户端](../../net/src/lockstep.rs#L2244)只消费来自现任房主的定向快照，等待同序号 Resync。新路径在更新帧号和槽位前，检查本端持有的开局、SteamID、两个槽位、轮次、已结算名次前缀、规则与开战帧。失败后仍可接收更正。没有重放购物、再次发钱或重置场景。
- [离线测试](../../client/src/steam/timeline/opening/trial.rs#L228)在二轮购物剩 120 帧时离场，分别错过 100、120、200、300、351 帧后恢复，继续到加赛结束。[独立校验](../../client/src/steam/timeline/opening/recovery/tests.rs)还覆盖整个首轮结算缺失、同房上一场快照、错误账目、错误来源、错误上行槽、错误屏障与更正、相邻开战帧以及不规范载荷。
- 实测在上面的完整对局命令加 `-FaultMode leave-c-shop2`，运行 ID 为 `lockstep-20261214T000754-7df80473`。只用游戏协议 Leave / ReconnectReq，保留 Steam、Lobby、进程和开局上下文。未模拟断网、退出大厅、重启或更换房主。

| 事件 | 权威帧号或本端下一帧 |
|---|---|
| 第一轮结算 | 1512 |
| C 停止提交和消费，发 Leave | 2068 |
| A 收到 Leave 并停止向 C 广播 | 2078 |
| A 在购物最后一帧将速度之靴升至 2，余额变成 31 | 2112 |
| A 响应 C，C 校验并安装恢复点 | 2198，恢复内容对应 2197 帧结束，过渡还剩 95 帧 |
| 第二轮物理开始、结算 | 2293、3251，平分后加赛 |
| 终局 | 5010，按槽位计分 0 / 2 / 1，金币 59 / 82 / 66 |

三端均退出 0。A/B 各应用 5011 帧，C 应用 4881 帧。C 的日志未填补 [2068, 2198) 的 130 个序号。房主确认离场到恢复的 120 帧与本地缺口不同，两者都超过历史缓存 60 帧。C 的 `recovered.bin` 为安装后的状态重新编码，报告器将其与 A 的开局、2197 帧后状态及开战帧校验，另逐帧比对 C 实际执行的 4881 帧。B/C 的 ReqFrame 次数均为 0。报告器在内存中分别篡改恢复内容、开局、开战帧、截断 C 记录或移除恢复点，五次均判失败。原始证据未改写。

**适用范围**。CBO2 只在实验入口生效。局标识当前只保护恢复点，尚未隔离同房重开后的所有 Frame 和 Input。旧世界上保存的本地未提交购物不能用于覆盖恢复后的档案。当前恢复要求本地留有已验证的开局，且未经历换主。跨进程归队、可信重新获取开局及换主后的新槽位映射还需单独设计。

### 2026-12-14 · 第二轮最后一笔购物后，A 主动把房主交给 B

- [交接逻辑](../../client/src/steam/timeline/opening/handoff.rs)只在统一帧实验入口生效。约定第二轮进入 180 帧过渡时停在同一边界。旧主在应用最终交易后发送一次 CBU1 广播。接收者先自己逐帧消费到该边界，再按字节比对开局、下一帧号、开战帧号、World 和 Meta。不会用对端快照覆盖本地分歧。缓存冲突、未来帧已入队、缺少凭据都不能接管。
- [实际交接](../../client/src/steam/timeline/opening/trial/live.rs#L186)通过现有 SetLobbyOwner 转移测试大厅。观察到新 owner 并核对同一大厅和完整参赛名单后，B 用 HostLockstep::takeover 接手，将输入阶段设为当前阶段。A 转为客户端，C 清理旧主缓存并重定向。新主的 Takeover 必须同时匹配来源、序号和名单。新主无需等待其他人逐帧确认。原槽位不变，物理机器 B 不必是玩家 1。
- [离线对照](../../client/src/steam/timeline/opening/trial/migration.rs)在第一、第二轮结算前后、第二轮最后一笔购买前后及终局前分别切到槽 1 或 2。共 14 种对照，完整消费后的每一帧状态都等于无交接场次。另测旧主迟到的帧、错误名单与身份、同序号不同余额、旧场次、超前快照、接管通知早于本地切换、新主首帧走 ReqFrame，以及旧主错过 65 帧后按原槽 0 归队并尝试冒用其他槽位。

**实机一，`lockstep-20261214T035006-0e4c09c2`，`-FaultMode handoff-shop2`**。交接和逐帧比对通过，控制层失败。第二轮第 2118 帧，A 以 5 金将速度之靴升至 2，余额 36 → 31。第 2119 帧开始由 B 产帧。三轮结算帧为 1518、3266、5011，比分按原槽位为 0 / 1 / 0、0 / 1 / 1、0 / 2 / 1，终局金币为 59 / 82 / 66。三份 0–5011 输入及帧后完整状态文件 SHA-256 均为 `74fb4b500f7eebd92916dcc876f50a3261d35344c4767f3f4f3b75e794880fbd`。

| 机器 | 槽位 | 交接后 | 从本机进入交接到应用新主首帧 | 本地提交加赛购买 → 权威入帧 | 退出码 |
|---|---:|---|---:|---:|---:|
| A | 0 | 客户端 | 358.797 ms | 3287 → 3295，卖出 | 0 |
| B | 2 | 房主 | 144.291 ms | 3287 → 3287，升级 | 0 |
| C | 1 | 客户端 | 1209.678 ms | 3287 → 3348，购买 | 0 |

- C 看到新 owner 后到处理 Takeover 之间约 961 ms。61 帧是 C 的提交游标与实际入帧的差值，包含进度差、传输和调度，不能解释为单向延迟或精确队列长度。旧实验循环每个时钟节拍最多消费一帧，交接后又重设本机时钟，因此已经积压的帧无法靠这个循环主动追赶。正式 GUI 本来就有 [should_step_more](../../client/src/main.rs#L252)。现将实验客户端接入相同判断，记录待消费帧和额外消费数。此改动晚于实机一。离线模拟网络队列积压 61 帧且无丢失，房主照常每次产 1 帧，客户端每次最多 10 帧，连续 7 次更新后积压为 52、43、34、25、16、7、6，实际消费的各帧与房主相符，购物只扣一次。
- 自动化在 wait_complete 写入 controller-events.jsonl 时遇到共享冲突，持锁者未确认。确认三端都已独立写出 complete 并仍在等待后，手动补发原 Release 并回收日志。原控制器退出 1，缺失 controller.json，保留原报告器的 `handoff_verified=true`、`passed=false`。补采过程另存 recovery-controller.json。A 有一条 IPC assertion，进程退出 0。没有据此判断网络或结算异常。
- [控制器](../../tools/steam-phase1.ps1)改为追加事件时捕获写入异常，在 controller.json 单列失败行并保留自动化失败，允许继续 Release 和日志回收。离线独占文件试验确认中间行进入备用记录、后续事件仍可写入。报告器在内存中分别移除接管、替换 owner、改首帧、重复提案、改交接序号，五项均拒绝。

**实机二，`lockstep-20261214T035553-6ffe1a78`，`-FaultMode handoff-overtime`**。预定第二轮平分结算后立即交接。部署 C 时 EXE 已传成功，DLL 的 SCP 连接关闭，返回 255。三机均未发出启动命令，游戏判定 NOT_RUN，部署失败。原因未定位，未重试。原控制器随后还收集了不存在的进程日志。现已限制为只清理和收集发起过启动的节点，明确记录启动列表。离线用 SSH 和 SCP 替身重现同一部署失败，未下发 Start、Stop 或回收请求，报告保留控制错误。未改变旧报告。

**范围**。本轮为测试入口中一次事先约定的完整交接，A 没退房。尚未验证新版追帧的三机表现、加赛交接、原房主失联、跨进程恢复、交接时未入帧的购物和正式界面。当前规则不能用于假设失联者一定能交付最后一份快照。

### 2026-12-16 · 加赛交接和原房主突然失联

**实机，`lockstep-20261216T023751-91dbfaa1`，`-FaultMode handoff-overtime`**。部署、认证、交接、三端完整对局、Release 和自动回收通过。三机 EXE、DLL 分别一致，各自退出 0。三个结算帧为 1507、3246、4991。A 处理完第二轮平分结算后，三端均核对了包含加赛决定的同一份状态。B 从 3247 开始产帧。终局按槽位计分 0 / 2 / 1，金币 59 / 82 / 66，三端 0–4991 完整记录的 SHA-256 均为 `f66054d2e266c2b7f41eb17078300a7de910b1e6ef75c8a5dcd1b25d9b4d8514`。A 的 stderr 仍有 IPC assertion，本轮未见它影响游戏或退出。

| 机器 | 交接后角色 | 本机交接至首帧 | 首帧后积压 | 本局额外追帧数 | 加赛买卖提交 → 入帧 |
|---|---|---:|---:|---:|---|
| A | 客户端，槽 0 | 377.819 ms | 0 | 0 | 3267 → 3271 |
| B | 房主，槽 2 | 241.449 ms | 不适用 | 5，接管前 | 3267 → 3267 |
| C | 客户端，槽 1 | 1254.897 ms | 58 | 56 | 3267 → 3310 |

C 在应用新主首帧后约 33.4 ms 就提交了加赛购买，当时仍在追帧。相差 43 帧包含已排队的历史帧和传输、调度时间，不能折算为单向延迟。两次换主的触发时间不同，不用 61 与 43 的差值评估追帧提速。保留正式客户端原有本地追帧预算，房主不等逐帧确认。

**离线，原房主来不及交接**。[突然失联的离线测试](../../client/src/steam/timeline/opening/trial/migration/loss.rs)在内存传输里独立控制最后一帧的送达对象。用 A、B、C 分别表示原房主、接任者和另一位买家，槽位 0、1、2 与实机的 B、C 排序不同。A 在首轮第 299 帧处理 C 购买速度之靴，随后不再发 Leave、交接包或快照。

| 第 299 帧送达 | 验证到的结果 |
|---|---|
| B 和 C，B 尚未应用 | B 先消费已收到的旧主帧，双方在 300 对齐。B 接管，旧主槽位保留，双方到 480 逐帧一致。 |
| 只有 B | B 拥有完整购买证据。C 可从经授权的 B 定向归队，正确恢复过渡或已经开始移动的世界。 |
| 只有 C | 直接用 B 自己的进度调用 takeover 会重发不同的 299。C 已消费旧帧会忽略替代帧，双方到达同一序号仍拥有不同余额和物品。此为刻意绕开正常交接条件的反例。 |
| 两端均未收到 | C 发出同一购买请求，分别让 A 在截止前处理或未处理。原主两种结果不同，B/C 可见状态、下一帧与队列完全相同。无法从存活端的信息判断旧主是否接受该交易。 |

[定向恢复](../../client/src/steam/timeline/opening/recovery.rs#L218)增加一道保护。修复前，上述只有 C 收到的情形中，C 能接受序号 301 的冲突快照，把已经收到的购买撤销。统一 FFA 从购物截止到同轮结算前不会改写档案，过渡期间物理也不推进。若本地已观察到截止，拒绝同轮战斗中改变档案的恢复点。在首个物理步执行前还要求完整状态相同。错误恢复在 301、480、481、500 均被拒绝且不会改变本地进度。已见和未见成交的客户端分别在 300、301、480、481、500 接受正确恢复。以上针对实验路径，不能据此声称 GUI 已支持突然断线接管。

**实机，`lockstep-20261216T024531-f7f1faaf`，`-FaultMode leave-c-kickoff2`**。同一房主，C 在 2106 看见 A 的最后一次升级后，于本地下一帧 2197 发送 Leave。A 在 2203 处理离场，2287 开始战斗。C 在 2324 归队，已错过首批 37 个战斗帧。C 请求至恢复耗时 98.450 ms，按 C 本机时间计算。C 的 recovered.bin 与第 2323 帧结束时 A 的完整状态、开局和开战帧匹配。A/B 各应用 4998 帧，C 应用 4871 帧，未补造区间 [2197,2324) 的 127 帧。其余实际应用帧全部一致。三轮结算帧为 1506、3245、4997，比分与金币和上轮相同。三机退出码为 0，控制和回收通过。保留原进程和 Steam 大厅，不涉及断网、重启或换主。

实机数据位于 `target/steam-unified-shop/<运行 ID>/`。对照 [统一帧报告器](../../tools/steam-unified-report.py) 和 [离线验证](../../tools/test_steam_unified_report.py)，比较完整帧记录、实际交接事件或归队缺口与恢复文件。两次实机使用各自目录内的构建，后一次包含新的恢复检查。

### 2026-12-16 · 旧房主未交付快照时，以新房主的进度继续

以下是第一版实验记录。后续已放开小局结算边界，并允许新主使用原房主的整场终局快照。

**限统一帧试验入口。** [接管](../../client/src/steam/timeline/opening/recovery/loss.rs#L109)只处理本场原房主首次离厅。核对当前大厅、原始固定槽位、原房主缺席、新 owner 是在场参赛者。接任者先消费已收到的连续旧帧，不采用未经应用的较新快照或同序异态缓存。保留离线角色槽位，清空旧输入，按自己的下一帧号广播 Takeover，随后正常产帧。没有增加日常确认或 Lobby 进度变量。

其他玩家在[迁移等待](../../client/src/steam/timeline/opening/recovery/loss.rs#L243)中停止消费，按已核实的 owner 和开局名单校验提案，再发 ReconnectReq。定向快照、槽位和对应 Resync 全部通过后一次性替换 World、Meta、下一帧号和本轮开战帧号。恢复前再次检查大厅。普通归队和主动交接没有获得回退权限。新主起点早于本机时，按起点计算被替代的历史长度，即使收到的快照已比本机更新。当前试验上限为 60 帧，按已执行的模拟帧计算，与等待了多少秒无关。下文单帧结算核对通过时没有回退。

- **允许**。接管点在本轮购物截止之前，可整体撤回刚完成的购买、出售或升级。战斗期间仍未结算的本轮物理状态可恢复。按本机档案是否真正发生变化产生 `shop_changed` 标记，后续 GUI 可据此提示检查金币和装备。
- **拒绝**。已经观察到小局结算时拒绝回到该结算帧或更早。整场终局拒绝重新进入迁移。同一轮已过购物截止的接管点不能改写购物档案。超过试验上限、身份或局次错误、已结算记录冲突时不安装。
- **离线**。[交易和恢复条件](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L441)覆盖第 299 帧四种送达组合、先后到达的提案、快照先于或晚于新主重新产帧、买卖及两类升级、旧主迟到、错误槽位、切换房主及恢复证据不匹配。[自然死亡与结算](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L732)使用真实移动和熔岩伤害。首次未结算的死亡可回退，继续推进后只发一次轮奖。第二轮末次购物回退保留第一轮奖励。错过小局或整场结算帧时，已结算端拒绝回退。

**三机实测**。在 [专用测试入口](../../client/src/steam/timeline/opening/trial/live/loss.rs#L68)中，只有 C 购买一双 5 金币的鞋。为精确命中最后一帧，A 在 299 等待真实订单，向 C 正常发送，向 B 的第 299 帧只在测试传输层拦截一次。A 不发游戏交接快照或 Leave，退出 Steam 大厅后继续处理回调直到回收。没有强杀进程或切断系统网络。使用 `-UnifiedShop -LockstepFrames 600 -Rounds 1 -AuthMode auth-gate-only -TimeoutSeconds 220`，按下表选择 FaultMode。证据在 `target/steam-unified-shop/<运行 ID>/`。

| 模式 / 运行 ID | 继任者 | 实际结果 |
|---|---|---|
| `loss-cutoff` · `lockstep-20261216T033205-5bec0cc1` | A 指定 B 后离厅 | A/C 在 299 成交，C 剩 55 金币。B 从 299 接管。C 撤销旧主 1 帧，安装 B 在 365 结束时的完整状态，恢复至 60 金币、无鞋。366–599 共 234 帧相同，502 首次包含 C 的移动。A/B/C 原始应用记录 300/600/534 条，退出均为 0。 |
| `loss-auto` · `lockstep-20261216T045144-6519aa16` | A 直接离厅，Steam 选中 C | C 已执行第 299 帧，从 300 接管。B 安装 C 在 367 结束时的完整状态，保留 C 的鞋和 55 金币。368–599 共 232 帧相同，503 首次包含 B 的移动。A/B/C 实际应用 300/531/600 帧，退出均为 0。A 的 stderr 有一次 IPC 断言。 |
| `loss-cutoff` · `lockstep-20261216T045348-ad9219ea` | 与自动选主使用同一构建，指定 B | B 从 299 接管，C 撤销旧主 1 帧，安装 B 在 358 结束时的完整状态，恢复至 60 金币、无鞋。359–599 共 241 帧相同，504 首次包含 C 的移动。A/B/C 实际应用 300/600/541 帧，退出均为 0。 |

三轮均为 AppID 908660，身份槽位 A/B/C 对应 0/2/1。每轮三端的 EXE、DLL 一致，30 个执行文件快照与当轮 manifest 哈希一致。首次指定 B 的 EXE 为 `AA0ACAE8D510114E32925924F4B61B014D584FB596882E6DB34CFB794B0980AD`。后两轮 EXE 均为 `9352721186DA3D9A4B264C5316F6809AFCC433827FF6EF04E44FBDF9D951ABF2`，账号顺序、30 份源码及配置哈希也一致。各轮客户端从本地观察到旧主缺席、确认继任者到安装快照的单调时间差分别为 1129.407、1144.995、1023.365 毫秒，不含前面的掉线检测和所有权转移时间。最终 Steam 工作区测试 909 通过、0 失败、40 忽略，独立报告器离线测试 7 通过。

[独立报告器](../../tools/steam-unified-report.py#L267)按两条权威历史对齐原始记录。核对旧主和购买者的完整 299、落后一端截至 298 的前缀、接管点或恢复点的实际字节、恢复后所有权威输入和 World + Meta。快照覆盖的帧不计入本机应用次数。分支不同不要求整份 frames.bin 哈希相同。

**后续提示设计，尚未接入 GUI**。迁移等待复用[现有遮罩](../../client/src/main.rs#L5815)。恢复完成后只在本机显示一次[顶部提示](../../client/src/main.rs#L7247)。`shop_changed` 为真时提示“房主已更换，最近的购物有变化，请检查金币和装备。”仅丢失战斗进度时提示“房主已更换，最近的操作可能未保留。”进度纯前进时不报交易撤销。未安装状态或已经退出房间时不显示恢复成功。

### 2026-12-16 · 接任者恰好少了小局结算帧

以下是第二版历史实验记录。此版实现存档在该轮 `executed-sources`，目前不再要求逐帧重放中间购物来证明新旧结算完全相同。

**只在统一帧试验入口启用。** 旧房主 A 只把最后一帧发给 C，新主 B 落后一帧。原规则会在读取 Takeover 时直接拒绝，即使 B 接下来独立算出的结果完全一样。新规则保留不撤销结算的约束，只增加一种向前恢复方式。

1. 旧版边界。C 必须刚结算且未消费下一轮购物帧。B 的接管序号必须恰好为该结算帧。原房主必须离厅，B 的所有权与槽位按原规则验证。整场结束不重开。
2. B 正常推进，不等 C 确认。C 保留已发奖励和原状态。看到 B 发出后续帧再发一次原有 ReconnectReq，避免取到 B 还在战斗时的快照。没有增加常规确认、进度上报、Lobby 字段或新包类型。
3. 旧版只读查看已缓存帧。仅提供来自新主、归队屏障之前、序号在本端下一帧与快照之间的记录。按序在 C 的临时副本上重放购物，核对完整 World、Meta 及两个帧号。核对通过才安装定向快照和同序 Resync。不会在 C 上再执行一次结算，也不把临时重放记为实际应用。
4. 旧版离线反例。赢家在终帧移动时，两边名次、分数和金币全部相同，角色位置不同，拒绝恢复。单独篡改一枚金币也拒绝。首、中、末任一空闲购物帧缺失时，旧主发来的同内容帧不能补证。保留已结算状态，等待上层处理。接收队列仍上限 512 帧，第一版不在核对期间自动补缺口。

**三机实测一次**。用 `-UnifiedShop -FaultMode loss-settlement -Rounds 1 -LockstepFrames 6000 -AuthMode auth-gate-only -TimeoutSeconds 220`。6000 是上限，目标是进入第二轮战斗后再推进 120 帧。运行目录 `target/steam-unified-shop/lockstep-20261216T090005-e3dfdde0/`。AppID 908660，三端 EXE SHA-256 均为 `665BF92E24A38514BF63F52951102006FFB1CA1D2E31DBAD954EA44F60D1C936`。A 指定 B 为继任者再离开 Lobby，无游戏交接快照。故障是测试传输层在调用 SDK 前只拦截 A→B 的 2438，未模拟系统断网。

| 节点 | 实际应用帧数 | 观察结果 |
|---|---:|---|
| A，槽 0 | 2439 | 0–2438。第一轮名次为槽 0、1、2，各 70 金币。 |
| B，槽 2 | 3339 | 0–2437 与 A 相同。2438 用空输入独立结算，输入不同，完整结算状态逐字节相同。2439 买鞋，余 65 金币。 |
| C，槽 1 | 3272 | 0–2438 与 A 相同。核对 2439–2505 共 67 帧，本机从确认继任者到恢复耗时 1211.597 ms，撤回 0 帧。从 2506 到 3338 共 833 帧与 B 相同，3242 首次包含 C 的第二轮移动。 |

[独立报告器](../../tools/steam-unified-report.py#L291)核对终帧状态、原始输入、恢复点及后续实帧。另在 `target/settlement-check-e3dfdde0/` 用独立 Rust 程序从三端实际第 0 帧重算。C 在 67 帧覆盖段使用 B 的原始输入，复算每一步都与 B 的记录及 C 最终恢复点一致。三条轨迹各结算一次，B/C 均只执行一次购买。三端退出码 0，控制层无错。A、B 的 stderr 各有一组 IPC 提示。工作区 913 通过、40 忽略，报告器 8 通过。旧版 GUI 未接入。

### 2026-12-16 · 有限回退和整场结果

**小局按新房主的世界继续**。仅限第一次原房主突然离厅。按旧端下一帧号减去接管起点计算被替换的帧数，最少 0 帧、上限 60 帧。接管起点和快照的下一帧号可以不同。新房主持续推进，其他人不需要逐帧上报。没有额外等待几帧或延长结算画面。

1. [接管方](../../client/src/steam/timeline/opening/recovery/loss.rs#L191)消费已有连续帧。跟随者[核实身份后](../../client/src/steam/timeline/opening/recovery/loss.rs#L327)立即用现有归队请求取一次快照，校验开局、槽位、同序 Resync、战斗起点和更早轮次。通过后一次安装 World、Meta 和两个游标。普通归队没有回退权。
2. [小局尾部检查](../../client/src/steam/timeline/opening/recovery/loss.rs#L94)允许回到发奖前、替换已经发过的一次奖励，或从战斗直接收到新主已结算的数据。前一轮次的名次必须保留。按固定步长和冻结世界的时间反推本轮的开战帧。试验只覆盖同一轮战斗和随后购物，不保证跨下一次购物截止。结构校验仍依赖合法新主如实执行游戏规则。
3. [离线验证](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L889)涵盖早回复、晚回复、终帧移动不同、缺购物帧、购买后回退 2 或 60 帧、拒绝 61 帧、跟随者仍在战斗、伤害与击杀连杀重算。结算被替换用 `replaced_settlement`。单纯撤回奖励不报丢失购买。外部提示音、已写出的录像和 GUI 提示仍须单独处理。
4. **整场结束后不再发新帧**。[终局发布](../../client/src/steam/timeline/opening/recovery.rs#L105)复用 Snapshot。[已结束阶段](../../net/src/lockstep.rs#L1554)仍可回答归队。新主漏最后一帧但有有效终局快照时可直接采用。已结束的接任者能把固定结果发给缺两包的跟随者。[离线反例](../../client/src/steam/timeline/opening/trial/migration/loss.rs#L1130)也验证了无效快照被拒绝。若**接任者本人**既没最后一帧又没终局快照，其他人仅凭自己的结算画面无法证明新主知道比赛已结束。已结束的本机拒绝重开，尚未保证两端最终一致。

**独立经济问题，v117 工作区已修复**。v116 的[鲜血之剑](../../game-core/src/item.rs#L211)买入与升级各 8，二级[卖出](../../game-core/src/meta.rs#L516)返还 24。用 [ShopCommand](../../game-core/src/shop.rs#L69) 检查 22 个物品，只有这一条能清空装备并增加金币，100 → 92 → 84 → 108。修复前记录在 `target/settlement-rollback-20261216/prices.txt`。12 月 16 日的 `loss-settlement` 和 `handoff-overtime` 在改价前进行，`loss-final` 在改价后进行。

提交 `bea36e7` 按 [098c 的实际售卖脚本](../../../098c/out/war3map_pretty.j#L10497) 将二级售价从 14 改成了 24。原商店单位 `h007` 标明每级卖 7，[二级物品说明](../../../098c/out/w3t_strings.txt#L175)也写 14。v117 按说明返还 14，保留每次 8 金的购买成本和原战斗效果。默认 20 金走完一次剩 18。新增[全目录逐级购买再卖出](../../game-core/src/meta.rs#L1809)和[连续交易](../../game-core/src/shop/tests.rs#L256)回归。因同一笔卖出会改变后续可购内容，[联机兼容版本](../../game-core/src/lib.rs#L176)升为 117。

**实测小局回退，`lockstep-20261216T113038-0c58f8fc`**。参数与上一次 `loss-settlement` 一致，新清单记录 `settlement_policy=replace-tail-v1`。测试在 A 的最后一帧加入真实移动，保留只拦截 A→B 第 2438 帧的条件。三端 EXE SHA-256 为 `662E45B51E74B0D421EBCD72D4792039C4A43EA7F569CA3B846E94BE1B518BB8`。目录前缀为 `target/steam-unified-shop/`。

| 节点 | 实际应用 | 核对结果 |
|---|---:|---|
| A，原主 | 2439 | 0–2438 送达 C。终帧槽 0 横坐标 166.350823，World 哈希 `f6040d4a0851af34`。指定 B 后离厅，没有交付游戏快照。 |
| B，新主 | 3339 | 从 2438 接管，槽 0 横坐标 165.997934，哈希 `ea3f188bbb66e4ce`。双方名次、比分和档案相同。B 在 2439 买鞋，70 → 65。 |
| C，跟随者 | 3278 | 看到旧结算，放弃 1 帧。核实继任者到安装新主快照本机耗时 1094.079 ms。快照对齐 B 的 2499 帧结束，2439–2499 共 61 帧没有作为本机执行帧。2500–3338 共 839 帧输入和状态逐帧一致，3243 收录 C 移动。 |

三端进程退出码 0，控制和回收成功。A 的 stderr 有一组 IPC 提示。30 份执行源码及配置、三份 EXE 和三份 DLL 与当轮清单一致。独立检查见 `target/settlement-check-0c58f8fc/` 下 `check.rs`、`replay.txt`、`SHA256SUMS.txt`。复算时先核对 C 的旧结算等于 A，再从 2438 起用 B 的 62 个输入重建被替换和快照覆盖的部分，之后使用 C 自己的实际记录。此处 62 不是回退长度。最后 B/C 按槽位均为 70、70、65 金币和 1、0、0 分。没有重复发奖。

**另有离线测试，未混入上述实机**。[改变获胜者](../../client/src/steam/timeline/opening/recovery/tests.rs#L149)使用固定低血量和岩浆边缘位置，胜利额外奖励设为 3。仅改变一帧内向场内移动的玩家，按实际伤害和结算验证。原 0 号胜改为 1 号胜，金币从 73、70、70 改为 70、73、70。第二轮打平须加赛的分支可接受 1 号连胜的有效终局，反向不能将已结束的比赛重新开成加赛。

**实测加赛交接和整场快照，`lockstep-20261216T113611-4b9a2aac`**。使用同一套脚本，改用 `-FaultMode handoff-overtime`。本轮加入[收尾期间观察](../../client/src/steam/timeline/opening/trial/live.rs#L514)。三端 EXE SHA-256 为 `9FB6D7B1F11EE4AD841FFCE1F346B3C2D929285231E658F8DE12A0DF1D58D328`。不延长结算，没有等待逐端确认。此轮正常交接，不拦截终帧。

- 第 1515 帧比分 0、1、0，第 3254 帧 0、1、1。A 将房主交给 B，三端的第一帧新权威输入都是 3255。C 从开始交接到处理新主首帧历时 1401.866 ms，首帧后仍有 63 帧待消费，随后通过额外 62 步追赶。未执行的等待帧与已执行历史的回退上限分开计数。
- 第 4999 帧终局，按槽位比分 0、2、1，金币 59、82、66。三端各 5000 帧，`frames.bin` SHA-256 均为 `e79bf3391be0dc494c1a3c88574bf431a20a5a4a13d5cc635364a7f6b32fa274`。B 保存已发布的缓存，A/C 保存各自收到的结果。三个 `terminal.bin` 与各自实帧拼出的开局、游标和末帧状态逐字节相符，SHA-256 均为 `c6444fef07d6f28098d089c28e05c5fe45771d96f937c7052f8f70b5ae827c8c`。终局事件时间是本机读取缓存的时间。三端退出码 0。完整性清单见 `target/settlement-check-4b9a2aac-SHA256SUMS.txt`。
- [独立报告器](../../tools/steam-unified-report.py#L349)同时检查发布者、接收者与收尾顺序。只在内存模拟 C 的文件缺失、末字节修改和截断，三次均保留 `frames_equal=true`、判定 `terminal_snapshot_verified=false` 和整体失败。历史未采集终局快照的实验保留未验证状态。Steam 工作区测试 921 通过，0 失败，40 忽略。报告器 10 通过。自动化只覆盖无窗口实验入口。

### 整场终帧和终局快照同时缺失，12 月 16 日

**为什么不能补一帧空输入**。[离线反例](../../client/src/steam/timeline/opening/trial/migration/loss/final_tick.rs#L8)只在各端相同地布置临界血量和站位。第二轮第 1261 帧，A 往场内走，B 往外走，A 两连胜。B 如果没收到终帧和终局快照，从相同起点用空输入重算就会变成 1 比 1，进入第三轮商店。C 保持结算页只能保护自己。失败记录见 `target/settlement-missing-final-red-20261216-195028.log`。

**单一实验变量**。只在无窗口 `-UnifiedShop -FaultMode loss-final` 中，原主发布整场快照后，用 [SendLobbyChatMsg](https://partner.steamgames.com/doc/api/ISteamMatchmaking#SendLobbyChatMsg) 同时提供一份二进制终帧。沿用[现有大厅回调](../../net-steam/src/lobby_chat.rs#L180)，核对真实 SteamID 与事件来源，在指定大厅只缓存来自原主且匹配本场前缀的首份副本。与玩家文字分开，换厅清空。常规 GUI 未订阅。平时不发副本，不等执行帧确认。

[接任者](../../client/src/steam/timeline/opening/recovery/loss.rs#L204)仍先核实继任资格、消费连续权威帧和可用终局快照。若还差最后一帧，[在本地副本重算](../../client/src/steam/timeline/opening/recovery/loss/terminal.rs#L41)，需满足原局开局信息一致、序号恰好相接、实际进入 Finished、规范化编码和恢复状态摘要一致，才替换本机状态。摘要用于检测偏差，身份授权来自真实发送者及房主选举。没有接受 C 自报的分数。已经结束时不会重复执行。

**三机记录**。AppID 908660，单轮 FFA，`target/steam-unified-shop/lockstep-20261216T120017-8555f488/`。仅在 A 送往 B 的路径上、调用 SDK 之前拦截 Frame(2438) 和 Snapshot(2439)。A 指定 B 为大厅所有者并离厅，没有游戏交接。实测沿用真实移动和岩浆伤害，不使用离线反例的血量或位置。三机 EXE SHA-256 为 `F0898DBAEAF531C087DD8A169C33F057BF78FF7F430A7479BF8A7C797EE9CA11`。

| 节点 | 本机单调时间与证据 |
|---|---|
| A，槽 0 | 57.532 秒结算，57.533 秒已发送 140 字节副本，57.838 秒离厅。拦截事件表示测试入口检查过拦截标志，实际拦截发生在各自的发送调用中。 |
| B，槽 2 | 59.268 秒核实自己继任，下一帧应为 2438。59.269 秒取出大厅副本，59.270 秒按 2439 接管，停止产帧。副本读取至接管标记间隔 1.035 ms，包含文件记录和本地处理，不能代表网络时延。 |
| C，槽 1 | 58.182 秒消费原始终帧并结算，58.198 秒核实快照。没有回退或重新开赛。 |

三端各 2439 帧，输入、World 和 Meta 逐帧一致，均退出 0。A、B 的副本相同，三个终局快照相同。独立程序从各自第 0 帧状态重算 1–2438，均只结算一次，按槽位比分 1、0、0，金币各 70。检查材料在 `target/settlement-check-8555f488/`，含 `check.rs`、`replay.txt`、100 份文件的 `SHA256SUMS.txt`。三端 6 份 EXE/DLL 与 36 份归档源码及配置均已比对。

实测后对报告器做了单独修正。内存中模拟 A/B 副本或 C 快照缺失、截断、末字节损坏，原版会误报帧不一致。修正后 9 例均保留三端 2439 帧及一致性，单独标记损坏的证据并判整体失败。见 `negative.py` 和 `negative.txt`。原始报告及执行源码不变。Steam 工作区 927 通过，0 失败，40 忽略。报告器 11 通过，重读当天 9 份实机报告，整体判断一致。

**仍未覆盖**。本轮 B 在核实继任时已有副本。A 未发出副本就失联、副本迟到或三条信息都丢失、B 落后多帧，都不能靠本次结果保证恢复。这个测试知道事先安排了终局，因此要求副本实际到达。一般接管时，仅凭本端缺包无法区分普通战斗断线和比赛已经结束。不能据此给所有换主加等待或宣称正式客户端已修复。

## 决策

**以统一帧为主线，复用正式收发、授权、补帧、物理和结算。** 旧协议中已复现的错误用作新路径的反例。除影响现有玩家的紧急问题外，不再给旧商店或旧开局建并行恢复机制。下面的批次用于核对迁移时不能丢的能力。

| 已验证的反例 | 对玩家的影响 | 先保护什么 |
|---|---|---|
| [小局终帧撞上周期广播](STEAM_MATCH_FLOW.md#L445)、[奖励和录像](STEAM_MATCH_FLOW.md#L499) | 多推进一帧，胜负改变，原录像停在旧主的结算 | 普通归队不回退。实验中突然换主只替换最近尾段，不能叠加奖励，整场终局不重开 |
| [只读查看设置后退出](STEAM_MATCH_FLOW.md#L282)、[取消倒计时迟到](STEAM_MATCH_FLOW.md#L78) | 同一场使用不同轮数或奖励，有人独自进入首购 | 一个开局决定、一份已发布规则、一份参赛名单 |
| [归队临时世界](STEAM_MATCH_FLOW.md#L157)、[购物交易回退](STEAM_MATCH_FLOW.md#L347) | 未恢复的档案覆盖原角色，或房主离开时丢最后一笔交易 | 能入房、能提交档案、能提供接管进度分别判断 |
| [首帧和离场同批到达](STEAM_MATCH_FLOW.md#L393) | 重新开店，已经用过的帧号出现另一条指令 | 区分完成配置核对和战斗起点正式生效 |
| [暂停与双人归队](STEAM_MATCH_FLOW.md#L418) | 收得到房主消息仍可能超时，结果随更新频率变化 | 网络计时和渲染更新次数分离 |

只在归队时修正本机档案覆盖不了三个情况。接管者本人也可能丢分，其他玩家的交易可能已经从新房主的恢复数据消失，旧主的录像也无法还原后来的选择。

## 一、职责与边界

保留 [MatchPhase](../../game-core/src/meta.rs#L686) 描述游戏业务。v116 暂由 NetCfgSync 表示配置同步步骤。暂停、等待恢复、接管与这两者可以同时发生。离线路径已用 [Timeline::phase](../../client/src/steam/timeline.rs#L105) 从结算状态、下一帧和本轮开战帧推导可执行操作。不要再保存一份能独立写入的全局阶段。下图为目标流程。

```mermaid
flowchart TD
    A[第 0 帧确定规则和参赛槽] --> B[逐帧处理购物或空闲]
    B --> C[应用最后一帧交易并重置场景]
    C --> D[三秒过渡和配置核对]
    D --> E[本轮开战帧]
    E --> F[按序应用战斗输入帧]
    F --> G{本帧结束小局吗}
    G -->|继续| F
    G -->|结束| H[结算一次并保存结果]
    H -->|还有预定轮次且未提前结束| B
    H -->|整场结束| I[展示结果并服务恢复]
    B -.已保存档案.-> R[验证恢复来源与进度]
    E -.可恢复战斗起点.-> R
    F -.普通帧快照.-> R
    H -.已结算结果.-> R
    R --> J[一次安装世界、档案、槽位、下一帧和开战帧号]
```

图中恢复后回到已验证的阶段。不能默认回商店或默认继续产帧。

| 所在层 | 保留 | 需要收拢的决定 |
|---|---|---|
| game-core | World.step、击杀记账、MatchState 结算与排名 | 接收已确认的输入及配置。保留对局账目，不读取网络角色或系统时间 |
| net | 统一分派、身份校验、Frame/ReqFrame、槽位、快照和 Resync 配对 | 负责来源和有序传输。交给上层判断当前业务能否接受该快照 |
| client 对局逻辑 | 正式 Host 和 Client 调用路径、现有输入清理和暂停 | 同一套规则决定能否买卖、发配置、推进、发布快照、接管和安装恢复 |
| 录像及表现 | 现有 CBR、可选聊天文件、终帧画面、音效 | 消费已经确定的结果。不得因重新安装快照重复发奖或重演终场表现 |

**恢复要记录的最少信息。** 先从当前数据推导比赛身份、权威来源、原始槽与世界槽映射、已完成轮数、目标购物轮、已经应用的帧、next_seq、配置摘要和本地世界的来源。新实例构造的临时 World 没有提交资格。能成为 Steam 大厅所有者，也需要具备可恢复的有效进度才能产帧。不能只比较 seq 或给 Learning、Fighting、Finished 排固定大小，同一 seq 可对应上轮结算、下一次购物和新战斗起点。

## 二、实施顺序

### 第 1 批 · 终帧先结算，再发布一次恢复快照

从 [Host 产帧](../../client/src/main.rs#L8274)、[终帧处理](../../client/src/main.rs#L536)、[终局快照](../../client/src/steam/checkpoint.rs#L34)、[客户端比对](../../client/src/main.rs#L8620) 开始。保留 60 Hz 和现有 World 哈希语义。

1. 先扩充 [已有终帧测试](../../client/src/main.rs#L15325)。让新用例在现状下失败，至少有一次必须实际走“周期广播到期”的生产判断。可把这几行提成一个供生产和测试共用的函数，避免继续复制调度分支。
2. 一帧模拟完成后记下本次是否到哈希、存档、广播时点。双方仍在原来相同的位置生成和比对 World 哈希。结算会取走击杀队列，**不能把结算前序列化的 World 字节和结算后的 Meta 拼在一起**。
3. 正常帧保持原有 30 帧本地存档与 150 帧广播。小局终帧先结算、记录终帧，使用同一份结算后的 World 和 Meta 更新本地恢复点。恰逢广播时只发已结算版本。整场 Finished 无论是否到期均广播，不能同时发两版。保留 ReqFrame 对真实终帧的补发。
4. [接管选择](../../client/src/steam.rs#L482)增加独立防线。若本端已确定该轮结束，拒绝同轮同序号的结算前战斗缓存。保留同序号的新购物变更、缺终帧后的合法已结算恢复和下一轮有效战斗起点。不要改成所有相等序号一律丢弃。拒绝候选时确保 [HostLockstep::takeover](../../net/src/lockstep.rs#L656) 不会从另一处缓存重新选回它。
5. 若只剩无法证明的新房主，应进入有界等待或明确的恢复失败，禁止凭空制造一帧来“补结算”。截止前尚未收到的指令和已结算的终帧是不同情况。

**验收**覆盖 899/900/901、1499/1500/1501 帧、房主计数与全局序号错开、终帧和 Leave 同次或分次到达、B/C 分别接管、旧主主动离开和静默、旧主回归及不回归。每组核对已应用序号、胜者、击杀、助攻、累计伤害、连杀、金币、名次和轮数。终帧缺失但合法快照已到仍可恢复。两轮局末轮同分须直接结束，本版本完整录像能校验。

### 第 2 批 · 固定开局资格和规则

将 [房间设置查看与编辑](../../client/src/main.rs#L10207) 的本地草稿、已发布值、已开局规则分开。非房主关闭查看页不写回旧副本。房主放弃编辑不影响已发布值，重新发布影响玩法的设置后作废旧准备。以房主可验证的开局决定和该次参赛名单作为首购入口。倒计时仅用于显示与本地操作限制。保留合法重入和已有开局通知补发能力。

先测 B 查看时 A 改值，B 用 Esc、O 或点击关闭。覆盖取消通知在 2 秒锁定点前后到达、短暂空位、旁观者、换主后再开局。验证三端实际生成的 World、Meta、总轮数、初始金币和实际参赛槽。沿用已有授权回归，不能把大厅成员自动视为参赛者。

### 第 3 批 · 让购物提交和接管共享一个战斗起点

- 购物期间，把本机与客户端的有效交易合并到同一份权威档案后再决定发布。先处理本次收到的购买，再回答需要该版本的定向归队。主动离场检查有没有未发布的交易。对离线者按已接受的同轮进度恢复，结算收益不能被上一轮配置覆盖。
- 保留已有三秒过渡和自动摘要核对，无需玩家再按一次确认。区分「商店截止」「已构造待核对世界」「可以从此处开战」。核对通过只说明参与核对的配置相符，不能证明其他人已经持有可接管的战斗起点。见 [all_shop_peers](../../net/src/lockstep.rs#L1092) 和 [commit_combat_snapshot](../../net/src/lockstep.rs#L351)。
- 优先复用 Frame、ReqFrame 和定向恢复。第 0 帧与普通帧共用帧号和补帧缓存。若第 0 帧已淘汰，恢复点需包含开局标识、可信名单、已生效规则、当前进度和本轮开战帧。不能靠本机倒计时或未确认草稿构造基线。
- **协议决策点**：旧主在本地提交后、首帧发出前退出，其他节点可能无法区分“已提交但没有下行”和“从未提交”。不能靠本地推断保证两者可区分。若要承诺跨换主保留这次提交，需定义对外生效时刻及可恢复者持有的凭据。先评估复用现有权威快照与摘要，若仍有歧义，再提议将本次开局、权威代次、目标购物轮、配置与名单摘要、起始 seq 绑定到明确的提交记录，并约定缺凭据时如何重新核对、暂停或中止。仅多发一包不能保证其他人收到。变更前独立评审版本隔离与断线兼容。
- 验收首购及第二轮、购买/升级/卖出、原始槽有空位、最后一笔与归队同次到达、两人同时归队、首帧与 Leave 同次到达。比较交易前后余额和实际移动距离，同一已应用权威帧不能换内容。

### 第 4 批 · 统一恢复检查与清理

让 [同主恢复](../../client/src/steam.rs#L25)、[迁移恢复](../../client/src/steam.rs#L398)、[普通归队](../../client/src/main.rs#L5567) 和 [新房主接管](../../client/src/steam.rs#L482) 共享候选检查。各入口仍保留自己的来源授权。先验证来源、名单、槽位、阶段与进度，再安装。当前 [recv_rejoined_world_if](../../net/src/lockstep.rs#L2140) 在接受后就更改帧基线和上行槽，不能等到此后才拒绝业务状态。应在提交前提供必要的候选字段，拒绝时保留原有效世界。

| 事件 | 清除或替换 | 必须保留 |
|---|---|---|
| 暂停、恢复倒计时 | 停止模拟，继续收包和判活 | 已起手施法、有效世界、原有暂停规则 |
| 已确认进入新战斗 | 清旧输入、临时瞄准、旧轮核对，按正式流程重建玩家 | 已确认的背包、金币、比分、累计伤害和连续 seq |
| 归队或接管 | 旧来源队列、过期哈希和本机暂存指令；重建判活与恢复时间 | 经验证的 World 内动作和施法、同场玩家账目、有效快照后的待处理帧 |
| 小局终帧 | 消费一次死亡记录，结束本轮战斗 | 已结算档案、原始终帧补发、局间学习数据和录像 |
| 整场结束与退出 | 先固定结果，离开结算页才清会话 | 结算页的恢复服务、已经写出的完整或部分录像 |

清理复用 [clear_match_transient_input](../../client/src/main.rs#L5349)、[reset_round_inputs](../../net/src/lockstep.rs#L1271)、[retarget_host](../../net/src/lockstep.rs#L1951)、[install_rejoined_world](../../client/src/steam.rs#L685)。不要在每次归队时调用 reset_round。重进后未拿到正式快照又退出、连续换主、旧主迟到、槽位变化均须验证。

### 第 5 批 · 高刷和网络等待单独调整

| 用途 | 采用的时间 | 验收 |
|---|---|---|
| 模拟、技能前摇、碰撞、补帧应用 | 权威帧序和固定 1/60 秒步长 | 无帧不推进。相同输入的结果不随渲染频率改变 |
| 暂停恢复、冷却 | 房主本地单调时间或固定控制节拍。保持当前名义 3 秒、5 秒 | 暂停时计时仍能完成。不因 240 次更新而四倍加速 |
| 归队、迁移、心跳 | 本机单调时间；失联、收到暂缓消息、长时间无进展分别计时 | 暂停期间能判活，合法等待不误报失联，持续失败可有界退出 |
| 补帧与恢复请求节流 | 第一次立即发送，后续按经过时间限制。同一更新内的追赶步不能重复加速 | 对照首发时刻、间隔、总次数与真正恢复时间，不按显示器标称刷新率推算 |

先保留原有名义时长，测 30/60/144/240 次更新每秒、双方频率互换、卡顿后追赶与暂停跨过核对。改变超时预算须有明确的行为定义。见 [tick_pause](../../net/src/lockstep.rs#L596)、[归队请求](../../net/src/lockstep.rs#L2115)、[迁移探测](../../client/src/steam.rs#L272)。高刷不需要更换锁步协议，也不能修复同序号回退。

## 三、三机验收与发布条件

1. 每批先跑对应离线反例和正例，再跑现有 game-core、net、Steam 客户端测试。优先把离线抽取代码中的关键路径替换为生产和测试共用的纯函数。默认通过、主动启用的忽略测试和实机结果分开记录。
2. 用同一候选构建和正式测试账号。A 房主，B/C 玩家，首轮用无调试器的正常两轮 FFA 对照。沿用现有 SSH 启动和证据回收，记录实际邀请、入房、身份、构建、阶段与帧号。先确认无故障下三端都按约定轮数结算，最高分并列时显示平局。
3. 只改变换主时刻。由本地测试脚本根据已应用帧或游戏内已有测试事件触发正常离场，不能依赖从 A 临时发 SSH 指令命中单帧。记录旧主真实产帧计数、快照阶段、客户端最后收到的版本和新主选择。未命中周期点或已收到更新的学习快照时列为对照，不能当成缺陷复测通过。若现有脚本不能精确命中，保留离线确定性复现，单独评估测试专用触发点。
4. 依次验收购物末次交易、双人归队、暂停跨过截止、混合更新频率、同房连续换主和下一场重开。自动核对帧、档案和名次。原主录像只证明本段，后继权威以三端事件和实际状态核对。
5. 首批不要求改 Steam SDK、SteamTransport、正式计分、战绩、聊天或 CBR。若影响不同版本间恢复语义、状态序列化或确定性，发布前必须评估 [版本隔离](../../client/src/main.rs#L10973)，不能只按编译通过判兼容。

## 四、暂缓的独立事项

- 岩浆贡献是否按 098c 拆出单独的助攻统计，先决定玩法，再做有版本意识的改动。不要与终帧发布放在同一批。
- 是否需要跨房主接力录像，先保留现有完整性验证。仅有部分文件时明确标注截止帧和缺少终局。不得把多个房主的文件直接拼在一起。
- 当全部阵亡时，排名第一、实际存活、轮胜三种含义是否需要分别展示。此项不影响先修复额外战斗帧。

**下一步先接入正式 FFA 的开局和购物输入**。让同一份 World 和 Meta 从第零帧进入商店，按帧决定截止及 180 帧过渡。避免把本地预扣与权威扣款同时执行。优先覆盖两人同帧下单、最后一帧成交、跨截止的旧操作、暂停、归队和录像起点。

目前结算后 Q 走[退回菜单](../../client/src/main.rs#L9182)并离厅，下一场正常新建大厅。[传输层](../../net-steam/src/transport_steam.rs#L585)按大厅隔离，不能据此保证在同一大厅从零重新开局时丢弃旧帧。归队快照核验完整开局记录，普通 Frame 和 Input 没有独立的场次号。优先验证正常换厅重开，若增加同厅再来一局，先补同厅旧输入与旧帧隔离。
