# 联机输入与确定性复核

## Steamworks 官方文档与当前实现（2026-11-11）

- [ISteamNetworkingMessages](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages)：同一目标、同一频道的可靠消息，**如果收到**，按发送顺序且各收到一次；不同频道或非可靠消息不享有同样顺序保证。现行 `net-steam/src/transport_steam.rs` 使用可靠发送、频道 0，并对单个 peer 的待发送队列按 FIFO 处理。因此，先前“同一 host 的旧广播快照 → 新定向快照 → Resync”的测试顺序与官方约束相容；这不是这些包在现实中必然留在队列或必然送达的证据，也不能推导不同发送者之间的顺序。
- 同一官方文档说明会话可能需要握手，握手失败会报回调，成功没有对应通知，应由对端回复确认。`send_message_to_user` 返回成功不能证明应用层收到或处理；当前 `send_to` 在发送暂不可用时还可能先入本地队列并返回 `Ok`，队列每 peer 上限 1024，满时丢最老消息。因此配置期日志的 `ok=true` / direct 发送统计不能当作接收确认，历史日志里 host 和 client 对照仍有必要。
- [ISteamMatchmaking](https://partner.steamgames.com/doc/api/ISteamMatchmaking#GetLobbyOwner)：成员可读取大厅 owner；owner 离开后会自动选出另一成员。文档没有给出异常断线时的具体移交时限或所有客户端缓存刷新的时序；本项目旧日志中的约 40 秒经验不应当作 Steam 的固定保证。主动 LeaveLobby 本地立即生效、其他成员通过回调获知，无法据此推断游戏自定义 `Leave` 消息已送达。
- [ISteamNetworkingMessages 会话管理](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages#AcceptSessionWithUser)：远端先发起会话时须接受或向其发送消息才可接收；这本身不等同于业务层把消息身份绑定到当前玩家槽位。可达性、异常客户端及迁移旧消息仍需结合游戏身份规则核验。

### 本地发送/接收队列的边界

`SteamTransport::send_to` 的 `queued_sends` 是累计入队次数，不是当前队列长度或投递失败次数。历史 `logs_3/console-menu-full-20261014-210042.log:717` 有 `queued=163`，表明该旧构建曾发生本地入队，不能据此判定当时堆积 163 条或发生丢包。当前队列上限为每个 peer 1024 条，溢出时丢最旧；搜索现有 456 份 `console*.log` 未找到 `pending outbox overflow`，但溢出日志与其他发送失败共用前 10 次限流计数，且旧构建不一定有该诊断，所以无日志不证明没溢出。

`SteamSession::adopt` 调用的 `reset_inflight` 只清本 transport 的 `recv_queue` 和 `pending_sends`，没有调用 `ReceiveMessagesOnChannel` 排空尚在 SDK 中的消息，也不能撤回已提交 SDK 的发送。官方接口将接收定义为通过 [`ReceiveMessagesOnChannel`](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages#ReceiveMessagesOnChannel) 取出消息。由此只能确认本地清理范围，不证明旧消息一定残留、一定跨房间到达、或者 Steam 会话重建后的具体投递语义；如要验证跨局污染，需受控真实 Steam 测试或可替代 SDK 的传输测试，并考虑不误丢新会话消息。协议级对局标识/轮次隔离也应结合归队与迁移一并设计。

日期：2026-11-10。范围为静态检查与本机离线测试；未做 Steam 多账号或跨平台验收。

## 掉线和归队时的移动输入

`HostLockstep::mark_dropped` 与注释声称掉线玩家用默认输入“原地不动”，但 `default_input_bytes` 只是 `PlayerInput::default()`，不包含 `stop_move`；`World::step` 对 `set_target=None` 保留已有 `move_target`。因此如果掉线前世界里已有未到达的移动目标、且没有施法/束缚等其他状态清除它，掉线角色仍可能继续走向该目标；冰面惯性、击退和冲刺等还有各自的运动规则。默认输入不等于立即冻结角色，也不代表必然出界死亡。这是按现行锁步与移动代码静态追踪，未进行完整 Steam 对局验证。掉线是否应该继续完成已有命令，属于待明确的游戏规则。

另一个时序：host 接收过的最后一条客户端输入保存在 `last_input`；`mark_dropped`、掉线期间的默认帧和 `unmark_dropped` 均不清它。重新收到有效 `ReconnectReq` 时，host 先解除掉线；若下一次 `try_emit` 发生时尚未收到该 client 的新输入，会通过 `held_input` 复用旧输入中的目标点。若目标此前已被到达/其他状态清除，或角色因击退等离开该目标，新帧可能重新设置旧目标；已记录的凤凰边沿复用问题也可能与此交叉，但需要状态仍有效等额外条件。重连是否经历此窗口、角色最终如何移动依赖网络与状态，尚未端到端或实机验证。未来设计掉线语义时应同时考虑世界内已有目标、`last_input`、排队命令和强制位移，单改默认输入或简单清空所有运动都可能改变预期手感。

`host_auto_drops_idle_client` 既有测试通过，只证明掉线标记及之后仍可产帧，并不推进真实 World 验证角色位置；其注释中“缺输入无法产帧”的描述也与当前固定节拍实现不符。后续适合在获准修改测试时增加锁步+World 联合场景，再以三账号观察掉线前目标、掉线期间运动及归队后首个有效输入。

关于另一人的归队是否会直接让正常玩家重置帧序：host 确实将归队响应的 `Resync` 广播给已知 peer，但处于普通战斗推进的 `ClientLockstep::step_frame` 没有处理该包，会将它忽略。因此不能简单说 B 归队会令仍正常战斗的 C 自动重置序号。迁移/归队期间显式调用 `apply_resync` 的特殊分支和扫包交错仍需另行验证，不能据此排除所有影响。

## 暂停期间的判活与主机迁移

**房主无通知中断时可能一直停在暂停界面。** 战斗客户端在 `step_frame` 没有取得新帧时，先检查房主 `Leave`，再检查缓存的 `cli.pause_view().paused`；如果暂停标记为真，即使本次没有收到任何房主包，也会调用 `steam_note_host_alive(now)` 清空静默计数并退出本轮检查。学习期 `pump_learning` 虽然返回是否收到 host 包，但后续 `got || steam_learning_paused()` 中，后者也包含缓存的暂停状态，因而同样可能持续刷新判活时间。`SteamTransport` 的会话失败回调当前只记录日志；客户端发起主机迁移依赖上面的 `Leave` 或静默超时等入口，而查询 Steam 新 owner 的迁移状态机本身要在进入迁移后运行。

具体情形：B/C 已收到 A 发出的暂停状态，A 的游戏进程突然终止或网络中断，没有可用的 `Leave`、后续帧或解除暂停状态到达；只要客户端仍留在相应暂停分支，上述判活不会按静默推进，可能不能自动进入主机迁移。主动通过游戏离开且 `Leave` 被收到会走另一条即时迁移路径；延迟到达的恢复状态或其他状态转换也可能改变结果。当前是完整调用链静态推导，尚未驱动完整 Game 或三机验证，不应称为所有暂停断线都会卡住。需要保持暂停时不误以“没有战斗帧”为断线，同时以真实收到的可信房主心跳或其他受验证依据判断存活。

**迁移后暂停次数可能恢复为默认。** 已用次数保存在旧 `HostLockstep.pause_budget`，`PauseState` 将各人剩余额度广播给 client；`HostLockstep::takeover` 却新建锁步主机，并未从 client 缓存视图或 world/meta 快照恢复该表。迁移后宿主按房间设置更新默认额度，未登记的身份查询回退默认值。假设设置每人 3 次且 B 已用完，A 离开、B 接管后，代码推导 B 的计数又会按 3 次计算。迁移期间系统暂停本身不扣次数这一规则不变；是否希望换房主重置次数属于产品规则，且实际显示/消息时序尚未实机验证。刚接管时默认值初始化为 3，下一次宿主更新才设置房间自定义额度，因此自定义额度也可能在最初广播窗口显示默认值，具体可见性需验证。

**暂停恢复计时使用 update 次数。** `tick_pause` 每次宿主 `Game::update` 调用一次，将恢复倒数从 180 递减；界面将剩余数除以 60 显示秒数。若宿主 update 速率稳定为 30 次/秒，纯按此计数约需 6 秒；120 次/秒约需 1.5 秒，且界面数字仍按 60 次/秒解释。实际 update 调度、限帧与抖动需要测量，不能将显示器刷新率直接等同 update 速率；计时是否希望跟墙钟一致也需设计确认。

现有 `cargo test -p net --offline pause_` 的 3 项测试通过，覆盖正常暂停/恢复、系统暂停与重连暂停应答，但未模拟暂停期间房主无通知消失，也未验证迁移前后已用额度或不同 update 速率。未来应在允许修改测试后补受控状态机/完整 Game 场景，再使用三账号实机验证。

## 学习期判活与配置收集

**房主可能无法检测学习期静默消失的客户端。** `HostLockstep::poll` 收到客户端 `RoomState` 时将 `latest_input[c]=Some(...)` 并把 `idle_ticks[c]` 清零；后续只有 `latest_input[c].is_none()` 时才累加空闲计数。战斗时 `try_emit` 会 `take()` 这份输入，空闲计数才有机会增长；但 Steam 学习期 `steam_learning_net_tick` 只调用 `poll` 和 `auto_drop_idle`，不调用 `try_emit`。因此若房主在学习期收到了 B 的一次心跳，随后 B 的进程异常结束、没有收到 B 的 `Leave`，这条 `Some` 可一直留在缓存中，B 的空闲计数不再增长，`auto_drop_idle` 无法因静默标记 B 掉线。这是静态调用链，前提是该槽已参与且没有其他重连/离开等事件清理状态；不是完整 Game 或 Steam 实测。

学习期倒数结束后，host 进入 `HostGather`，首次 `reset_cfgs` 清除**未标记掉线**客户端的旧配置，再 `drain_cfg`；`all_cfgs` 会继续要求这名活跃客户端的配置。若 B 确实已不再发送、没有迟到配置通过 drain 且仍未被标掉线，HostGather 可能一直等它；该分支未调用 `auto_drop_idle`，也未看到针对缺客户端配置的独立硬超时。相反，正常主动离开且 `Leave` 被处理、B 重连并重发配置、残留配置碰巧到达等情况会改变结果。此情形是导致等待的一个具体候选，不能直接断定旧日志由此造成。

**交界处的主动离开也可能被当作旧包清掉。** B 从游戏菜单主动离开时，学习期会先发送当前配置，再发送一次 `Leave`，随后回到主菜单（`client/src/main.rs:5106`、`:5116`）。A 在学习期最后一次网络轮询之后切换到 `HostGather`，下一次 update 首先调用 `reset_cfgs` 和 `drain_cfg`（`:7781`）；后者实际消费所有类型的待收包，而不只是旧配置（`net/src/lockstep.rs:845`）。若 B 的最终配置和 `Leave` 恰好在这两次处理之间到达并被 drain 消费，A 既清除了 B 已存的配置，又没执行 `Leave` 对应的掉线标记；B 已离开也不会继续重发配置。若之后没有迟到配置、重连或其他状态转换补救，A 可能持续等待 B 的配置。A 若在学习期最后一次 `poll` 已处理 `Leave`，则 `reset_cfgs` 会保留掉线者配置，不能套用这个结果。

`audit_host_gather_preserves_leave_at_learning_boundary` 新增三人内存传输对照：模拟 B 依次发最终配置和 Leave，C 在清理后继续发送配置，A 依客户端调用顺序清理并收配置。若 A 在清理前处理 B 的消息，B 的配置被保留且 `all_cfgs` 为 true；若两消息排在待清队列，B 配置和离开消息都被消费，C 的配置到达后 `all_cfgs` 仍为 false，断言在 `AUDIT_HOST_GATHER_LEAVE_DRAIN` 处按预期失败。该测试验证 HostLockstep 及模拟调用顺序，没有驱动完整 Game、Steam 或证明此窗口实机频率；`Leave` 本身尽力发送，不能假定一定送达。保留有效离开消息时，还应考虑如何处理配置版本，不能直接把所有旧配置当作新轮有效。

`HostGather` 中后续依次调用的 `poll` 和 `poll_cfg` 也共用接收队列；`poll_cfg` 只处理 `PlayerCfg`，如果其他消息恰好在前一个 `poll` 结束之后、`poll_cfg` 收包时到达，也会被消费而不处理。窗口更窄，实际 Steam 是否会以这种时序交付尚未验证，不能把它当作已复现的常见故障。

**客户端的学习期超时并非严格 3 秒。** 每次学习期网络 update 在没收到 host 包、也不处于暂停/迁移等豁免条件时，`steam_cli_stale_ticks` 加 1；代码以 `静默时间 >= 3秒 || 计数 >= 180` 进入迁移，而不是等待 3 秒且同时满足计数。若某客户端在无房主包的窗口内稳定每秒执行 144 次学习期 update，计数约 1.25 秒即可到 180；房主在线集墙钟重播约每 2 秒，另有按房主 update 数广播的全量名单、周期快照和配置变化广播。如果后面这些消息在该 1.25 秒窗口都没有到达，可能提前进入迁移探测，即使房主仍在线。例子以实际 update 速率和消息间隔为条件，不能由屏幕刷新率直接推出，也不代表正常三机一定触发；真实消息频率、update 速率及恢复结果仍需验证。战斗客户端的同类计数在等待帧分支递增，但具体速率还受 accumulator 和收帧时机约束，不能直接套用学习期的算例。

旧日志核对：`logs`、`logs_2`、`logs_3` 共 456 份 `console*.log` 中，包含学习期房主静默提示的行共 91 条；其中 13 条含可解析的数字秒数，显示范围为 3.0–19.0 秒，没有显示值低于 3.0 秒的记录。数字按一位小数输出，显示 3.0 秒不等于原始计时必然达到 3.0 秒；另外 78 条不符合该数字秒数格式，不能用于这项比较。旧日志所属构建及运行条件不明，这些样本既不能证明当前版本发生过提前迁移，也不能排除未记录的短时误判。

现有 `host_auto_drops_idle_client` 测试在每轮 poll 后调用 `try_emit` 消费输入，验证了战斗式调用下能自动标掉线，但没有覆盖只 poll、不产帧的学习期；同样没有覆盖不同 update 速率下的客户端静默判定。后续应在允许修改测试时用受控消息和时间分别验证，并在三机测试前明确不依靠固定秒数硬碰时序。

## 配置完成时的参与身份名单与延迟显示

**配置包与全量身份名单分开到达时，客户端可能错过更新全量名单。** 房主依次广播 `PlayerCfgAll` 和装有全量身份的 `Participants`（`client/src/main.rs:7855`）；客户端一收到前者，就只在当次调用一次 `recv_participants`（`:8076`）。SteamTransport 使用可靠有序消息，但顺序不意味着两条消息必然在同一次接收轮询中都已到达：如果配置先到、身份名单尚不可读，这次调用返回 None，客户端仍完成配置并开战。其后到达的 `Participants` 被正常战斗 `step_frame` 作为**在线子集**缓存，更新 `steam_online`，不会更新 `steam_participants` 或按新全量名单重建头像 roster。若此前通过学习期 `ParticipantsAll` 等路径已经得到正确名单，此时没有名单错误；只有原本的 `steam_participants` 确实过时或次序错误才会产生后果。

房主学习期会周期广播不同包型 `ParticipantsAll`，学习期客户端可据此修正全量名单；但本次配置等待的 `recv_cfg_all` 会丢弃扫描时遇到的其他包，战斗收帧没有处理 `ParticipantsAll`。因此不能笼统地认为“偶尔没在配置完成当次读到名单，后面战斗中一定会更新全量名单”，也不能认为它一定一直错误：此前、以后学习期或重新同步都有机会改变状态。名单有误可能影响头像对应及迁移接管时玩家身份与世界索引的映射；选举本身以 `steam_online` 和 Steam owner 为依据，不能直接说全量名单过时必定导致选举错误。以上是静态条件推导，未做受控分包或真实 Steam 验证。

进一步核对显示：学习期客户端收到 `ParticipantsAll` 后，确实会替换不同的 `steam_participants`（`client/src/main.rs:5329`），但该分支不调用 `steam_rebuild_roster`；角色头像绘制则通过 `steam_roster` 的槽位查身份（`:3617`）。因此修正全量名单不等于当场修正头像映射：若旧 roster 的槽位对应已不同，显示可能仍旧错位或缺头像，直到其他路径重建 roster；配置同步成功读到名单和归队完成会分别重建。旧日志中有 51 条 `participants(full) <- host` 更新记录，表明旧运行中这类全量名单变化曾被记录，但没有记录更新前后 roster 的完整对应关系，不能把它当作头像错位实证，也不代表当前构建一定发生。

旧日志辅助核对：同一批 456 份 `console*.log` 中，匹配到 142 条 `got N player configs ->`，每条之后 5 行内均出现 `got participants ids=`。这只表明这些有相应日志格式的旧构建样本记录了当次取得名单，并不证明所有旧构建都有同样记录，也不能排除尚未出现的分批到达。现有 `cargo test -p net --offline participants` 的 3 项通过，覆盖参与掩码和学习期全量名单缓存，未覆盖配置与名单分次到达。

**房主迁移后的客户端延迟显示可能查错人。** HUD 与 `[stat] ... ping_host` 均取 `steam_participants.first()` 查询延迟，而迁移接管保留原参与顺序，用当前 client lockstep 的 `host_peer()` 表示真正房主（`client/src/main.rs:5577`、`:8235`；`client/src/steam.rs:300`）。例如原房主 A 在第 0 位、B 接管后，C 仍会查询 A 而非 B：显示可能是 `--` 或 A 的可用测量值，不能据此判断 C 到 B 的延迟。该项是显示和诊断口径的静态问题，不直接改变锁步模拟；还需实机确认迁移完成后 ping 采样和具体画面。

## 正常结束后归队历史的清理顺序

Steam 正常对局进入 `Finished` 后，玩家按 Q 返回主菜单会调用 `reset_to_main_menu(false)`（`client/src/main.rs:7577`）。该函数在 Steam 清理块中先将 `steam_lobby_id` 置为 `None`（`:8843`），后面才在 `!keep_rejoin` 分支尝试 `if let Some(lid) = self.steam_lobby_id` 并调用 `mark_ended`（`:8888`）。按当前顺序，此处的标记调用不可达，正常结束这一步不会将该房间的历史项标为结束。

实际表现取决于是否已有已保存且符合时间、版本等条件的该局历史：定期 `persist_rejoin_session` 写入 `ended=false`；若相关记录仍是最新未结束候选，回菜单刷新可能显示上一局归队提示。其后 H4 大厅探活如果确认大厅不存在或不匹配，会另行 `mark_ended` 并撤下提示；用户忽略及归队失败后确认大厅关闭也有独立标记路径，网络超时则保守保留。因此不能说每个已完成对局都会永久显示归队入口，或据此认定旧日志中的某条提示由此造成。456 份旧日志中有 10 条正常结束返回菜单记录，其中 9 条所在日志此前出现过会话保存、9 条之后出现过 H4 探活；仅靠文件内这些计数不能确认同一局的历史内容、构建或最终界面。

现有 `cargo test -p client --features steam --offline rejoin::tests` 的 5 项通过，验证历史读写、候选筛选及显式 `mark_ended`，但没有驱动 `Game::reset_to_main_menu` 来检查调用顺序。未来应在临时历史文件和受控大厅状态下测试正常结束、主动离场保留以及 H4 补救；不要以删除全部历史代替针对当前局的状态更新。

### 归队发起和失败

**归队未能发起时提示可能消失。** 主菜单按 Y 先清除 `steam_rejoin_prompt`、设置归队目标，再调用 `enter_steam_mode`（`client/src/main.rs:7297`）。若 `steam_begin_lobby` 立即返回 false（例如没有可用会话或发起操作失败），`enter_steam_mode` 只切回大厅菜单并显示日志，没有恢复提示或清除归队目标（`:10347`）。这与异步超时、主动取消分别调用 `refresh_rejoin_prompt` 的路径不同；因为尚未进入 pending，异步失败处理也不会补救。已保存历史本身未在此处删除，重新启动或其他刷新提示的操作可能恢复入口；未驱动完整 Game 模拟失败，不应推断所有归队失败都有此结果。

**加入被拒且本地大厅数据缺失时，可能过早标记历史结束。** 异步归队若以非 `TimedOut` 错误结束，当前代码直接用 `lobby_data` 读 `matchkey`；值不是本作标记就执行 `mark_ended`（`client/src/main.rs:10439`），未在这一分支等待重新请求大厅数据的结果。工程所用本机 Steam SDK `isteammatchmaking.h` 对 `GetLobbyData` 说明：无该键或大厅 ID 无效都可返回空字符串；`RequestLobbyData` 则异步刷新数据。因此空值本身不能单独区分“房间确实结束”和“本端没有可用的该键”。需要同时出现归队被拒、房间仍在而本端该键缺失等条件；SDK 实际缓存及此组合能否发生尚未实机验证，不能把所有加入失败都视为误判。对照：H4 单独发出请求并等待对应回调，本机 SDK 注释将此请求的 `success=false` 描述为指定大厅不存在；不能把它和仅凭空数据的分支混为一谈。

同一 Windows 用户切换 Steam 账号的本地归队历史隔离不列入当前范围：用户确认暂不处理；当前测试以三台设备各登录自己的账号为前提。

## Steam 终局统计、成就与排行榜

**胜场按“曾获小局第一”计算，而不是终局积分排名。** `MatchState::finish_round` 每小局用 placement 更新个人 `best_placement`；整场结束上报的 `MatchSummary::won()` 将多人对局且 `best_placement == 1` 视为胜场，首胜成就和排行榜名次加成也用它。游戏终局排名另由 `final_ranking()` 按累计分数等计算。因此两名玩家在不同小局各拿一次第一、最终只有一人排首时，两人都可能满足 Steam 胜场/首胜条件。规则层注释明确写的是“拿到过第 1 名”，所以这可能是有意设计，不能单凭 098c 或胜场字面直接断言应该修改；需决定 Steam 胜场和首胜是小局获胜还是整场冠军。仅为静态对照，实际 Steam 上报受后台配置等条件影响。

**“全场无死亡”使用的是第一名次数，不是死亡次数。** `finish_round` 只给 placement 第 1 名的 `rounds_survived` 加一，`MatchSummary::flawless()` 以该数不少于总轮数判定；它没有查询死亡记录。普通全灭时 `world.placement()` 会把最后被记录死亡的角色排第一，即使无人存活，此人仍可能被计一次“存活”；若各轮计数最终满足门槛，有过死亡仍可能满足无死亡成就。反过来，如果团队模式结算时多名角色存活，排名按 ID 依次排列，只会给第一人加一次，其他活着的角色可能不满足该条件。实际还需考虑模式结算、加赛、死亡竞赛和复活等路径，不能据此声称每次全灭或所有组队对局都会错发。`cargo test -p net-steam --offline stats::tests` 的 5 项通过，但测试直接构造 `rounds_survived`，并未从真实死亡/结算推导该数。

**结果提示不代表 Steam 已确认。** `record_match_result` 即使成就设置或 `store_stats` 报错，也保留本地规则计算出的成就列表；调用方优先根据该列表显示“成就已上报”，其次才显示失败提示（`client/src/steam.rs:754`）。因此存在本地调用已报失败但界面仍显示成就上报的路径；Steam 后台是否实际授予还取决于 SDK 异步结果。该次上报在尝试前即置 `steam_stats_recorded`，排行榜句柄当时尚未就绪则跳过上传，这一局不会在同一调用路径自动重试。历史统计读取失败时也以 0 为加数基数，只有随后设置和保存成功才可能影响已有值；实际 Steam 行为与失败频率待验证。不能仅因界面或 `recorded` 日志就认定后台已成功保存。

**直接归队与排行榜查找的时序。** `steam_ensure_leaderboard` 只在普通房间更新中调用（`client/src/main.rs:9757`）；进程重启后直接从历史归队时，成功进房立即将 `steam_in_lobby` 置 false，跳过该房间更新（`:10664`）。如果本进程此前没有查到榜单，之后直接打到 `Finished`，排行榜句柄仍为空，本次结算不会发起分数上传或 TOP5 下载。该路径不妨碍其独立的统计/成就尝试；demo 本就禁用这些功能。若此前在本进程已查到句柄，则不能套用此结论；完整 Game 和真实 Steam 尚未验证。

普通进房也有后续边界：`steam_ensure_leaderboard` 一发出异步查询就置 `steam_lb_requested=true`；查询回调失败或没找到时只记日志，工程内没有再次清除此标志，回主菜单和进入新房间也未清除。因此一次查询失败后，同一游戏进程内后续房间不会通过该入口再查；重新启动会重新初始化标志。若查询仅是迟到，句柄回调仍可写入，但若到达时本场结算的单次上传机会已过，本场不会因此自动补传。判断发生概率需要真实 Steam 和后台状态，不能把旧日志当现版本实测。

结算时先异步发起成绩上传，再独立发起 TOP5 下载，没有等待上传回调；下载可能先完成，故展示结果不保证包含刚完成的成绩。榜单行缓存在跨局保留的 `steam_lb_rows` 中，下载失败不会清空旧行，所以后续结算可能继续展示先前成功读取的内容；这是显示时效问题，不直接证明 Steam 分数没有上传。全局 update 会持续泵 Steam 回调，回主菜单本身不等于立刻停止所有回调，但退出进程等情形的完成情况需要实测。

终局页还把空的 `steam_lb_rows` 统一显示为“排行榜：暂无数据（需在 Steamworks 后台建榜）”。首次请求尚未完成、成功返回空榜、下载失败或尚未取得排行榜句柄都可能让行列表为空；仅看这个提示无法断定后台没有建榜。前提是正式版开启统计且结算时已得到统计快照，demo 不显示该块；静态 UI 路径尚未做 Steam 实测。已有非空旧缓存时则显示旧榜单，属于上段不同情形。

历史日志仅作边界：456 份 `console*.log` 中有 304 条以 `[steam-lb] leaderboard` 开头的记录，均未包含当前成功日志中的 `found`；没有匹配到当前格式的上传成功、上传失败或下载完成日志。旧构建、后台状态和日志覆盖不明，不能因此断言当前榜单不存在、上传功能不可用或旧局一定未上传。

## 长时间复活对局的快照上限与恢复失败处理

`World::record_death` 每次死亡都将角色编号追加到 `eliminated_order`，`revive_player` 不移除旧记录，直到 `reset_round` 才清空。`world_to_bytes` 可以编码整个列表，但 `world_from_bytes` 的 `MAX_DECODE_ELIMINATED` 为 64，超过即返回 `None`；`snapshot_from_bytes` 因此也无法还原包含该 World 的快照。已有复活名次重复记录是相关原因，但普通短对局不会只因一次死亡就触发此上限。

此前静态推导现有核心反例：`audit_deathmatch_repeated_deaths_snapshot_roundtrip` 使用三名不同队玩家，一名玩家每次复活后被人为移到场外并设为低血量，另两人存活；延长缩圈延迟以维持场景。通过真实 `World::step` 连续记录死亡并按现有 4 秒机制复活，64 次死亡后的 World + MatchState 快照可解码，第 65 次死亡后的快照不能解码，预期失败标记为 `AUDIT_DM_REPEATED_DEATH_SNAPSHOT`。测试每次都确认另两人存活且 `round_over` 为 false，绕过了完整客户端的计分、阶段切换及网络路径，也没有使用真实 Steam；预设伤害/位置和缩圈延迟，不能据此推断实机发生率。该序列证明编码器能对核心产生的世界输出解码器拒绝的数据，不证明自然对局必然持续到 65 次死亡，也不证明之后的具体重连结果。

Steam 战斗期及学习期 `steam_rejoin_handshaking` 分支收到快照后，先尝试 `apply_resync`，再调用返回布尔值的 `apply_snapshot_world`，但没有检查这个返回值；即使解码失败、world/meta 未替换，仍会退出握手并输出 resumed 日志。`steam_do_takeover` 同样未检查该返回值；另一条原房主重连探测分支则检查了它。这里能确认代码缺少失败门控和日志可能误导，不能据此断定每次失败后序号一定前进、客户端一定发生何种表现或一定无法由其他机制恢复。`snapshot_meta_from_bytes` 只解析 meta，不验证 world，因此“能读到阶段”也不证明完整快照可应用。应在将来统一考虑编码端合法上限、重复死亡记录的真实用途、恢复原子性和失败重试，不能简单撤销防止异常输入占用大量内存的解码上限。

本次检查的玩家快照字段包括张力、施法冷却、指令队列、冲刺、复活时间、伤害矩阵和击杀队列，均有编码及恢复路径；这只覆盖所列字段，并不证明所有持续效果或时序均正确。`cargo test -p game-core --offline world_ser` 的现有 14 项通过，覆盖正常往返和部分非法数据拒绝，不覆盖上述 65 次死亡场景或完整 Steam 归队。

## 回合结束时的额外帧可能进入下一回合

> 本节保留较早的模型与探针。默认 Steam FFA 已在终帧后停止产帧，学习期的接收也已统一分派。现行回归替代离线脚本中依赖“学习期丢帧”前提的条目，见[切局时迟到的终帧](docs/reviewed/STEAM_LOCKSTEP.md#切局时迟到的终帧)。

Steam host 每次 update 可在 `while accumulator >= TICK` 内推进多帧；client 也可按 accumulator 或追帧推进多帧。普通回合 `world.round_over()` 在这些循环**之后**检查，而不是每个权威帧后立即停止。如果结束帧之后 host 在同一 update 又产生一帧，client 却在处理结束帧后结束自己的 update 并进入学习期，客户端可能尚未消费 host 多产的旧帧。`ClientLockstep::step_frame` 会把同批后续帧缓存到 `pending`；学习期 `pump_learning` 和 `recv_cfg_all` 不清这个 pending，普通配置完成也没有对齐起始帧。

`net::tests::audit_extra_old_round_frame_not_applied_after_config_sync` 使用真实 host/client 锁步状态机、两份核心 World、配置汇总广播和内存传输：受控安排双方在最后一名对手出界死亡后按不同 update 分组推进，client 留下一条旧帧；正常配置同步、两端重置下一轮世界后，host 开始新帧而 client 先消费旧帧。测试以不同移动目标区分前后帧，确认新轮基线原本相同，但各推进一帧后世界哈希不同。该 ignored 测试按预期失败，已纳入离线一键检查。

另一种到达顺序也有风险：client 处理结束帧后进入学习期，额外旧帧才到达时，`pump_learning` 会丢弃该帧，却不会推进 `expect_seq`。新回合首帧到达后，client 发现序号缺口并请求补帧；如果旧帧仍在 host 最近帧缓存里，host 会将它补发，client 随后把它应用于新回合。`net::tests::audit_learning_dropped_old_frame_retransmitted_after_config_sync` 用相同的锁步、配置同步和双 World 模拟验证了这条路径，检查了丢帧、补帧请求、补发序号和新回合哈希分歧，并纳入离线一键检查。这说明只在学习期丢弃旧帧仍不足以保证回合边界正确。

**上一回合的结算也可能不同。** `net::tests::audit_extra_round_frame_changes_settlement_and_score_survives_config_sync` 让两名低血量角色同时处于圈外，第一帧只有角色 1 死亡，第二帧角色 0 也死亡。模拟 host 在一个 update 推进两帧、client 只推进第一帧后分别结算：host 看到无人获胜，client 看到角色 0 获胜。测试按 `Game::settle_round` 的胜者计分和排名调用核心接口，再通过锁步配置收集/广播及 `PlayerConfig::apply_to`，角色 0 的比分仍分别为 0 和 1。`PlayerConfig` 同步购买配置和金币等，但不包含比分及名次等统计，不能依靠局间配置同步自动修正这种结算差异；最终排名也可能受影响。测试未运行完整 Game，亦未证明这组时序曾在 Steam 出现。这个结果意味着修复需要在**结算前**统一结束帧，仅解决下一回合的旧帧仍不足够。

**三人同样可构造此反例。** 新增 ignored 测试 `audit_three_peer_round_boundary_score_diverges_after_config_sync`，用三名模拟 Steam 身份和三个 World：先让一名玩家死亡而另两名仍存活，然后人为设置剩余两名低血量并令其在连续帧死亡。模拟 host 批量推进两帧、两个 client 各推进一帧；之后按核心接口结算并同步三人配置，0 号在三端分数为 `[0,1,1]`，测试在 `AUDIT_THREE_PEER_ROUND_SCORE` 处按预期失败。该测试使用内存传输，死亡前角色位置、血量和不同 update 批次均为受控布置，未运行完整客户端或真实 Steam；它证明用户现有的三账号数量足以构造模拟前提，不证明手工实测能稳定命中或实际发生频率。已加入 `tools/steam-offline-audit.ps1`。

同一测试增加相同结束帧的正向对照：host 在首个结束帧的 World 与两个 client 字节相同，三端采用该帧调用相同核心胜者/名次结算后，0 号分数均为 1。这只是对当前受控场景的比较，不代表完整客户端各模式的结算均已正确。按用户决定，比分分歧应优先修正结束帧及算分流程，不为此把比分加入 World 哈希；测试可直接检查各端分数和结果。

该三人测试进一步在配置同步后对三个 World 调用相同 `reset_round`：World 序列化字节和哈希相同，而完整 World + MatchState 快照不同，分别解码后 0 号分数仍为 0 与 1。这是**同一受控场景**的补充断言，说明世界哈希覆盖不到已存于档案的分数差异；不证明完整 Game/Steam 一定走到该状态，也不说明快照会自动比较或自动修复比分。

静态继续追踪终局：假设普通三回合对局前两轮双方各得一分，最后一轮发生上述胜者分歧且没有其他计分，host 以 1:1 进入 `MatchState::finish_round`，会按最高分并列规则追加一轮并进入 `Learning`；client 以 2:1 进入同一方法，则进入 `Finished`。客户端绘制和更新分别按本地 `meta.phase` 分支，`Finished` 分支还会调用 Steam 战绩上报入口，而 `Learning` 分支运行局间 Steam 网络节拍。因此存在两端分别显示学习页和终局页、对局无法按同一阶段继续及战绩上报分歧的风险。实际战绩上报还取决于功能是否启用、Steamworks 后台配置等条件，demo 会在上报入口提前返回。这里是把**已有受控结算反例**与现行分支规则组合得到的静态推论，不是新端到端测试；实际恢复、战绩上报及 Steam 时序仍待验证。

`client/src/main.rs` 的周期性分歧检测对 `world_to_bytes` 计算哈希，不包含 `MatchState`；快照打包则包含 world 与 meta。所以即使某次世界哈希相同，也不能据此证明比分、名次或对局阶段一致；后续变化可能间接导致 world 差异，也可能因不同阶段而不再正常进行同一检查。这一观察不表示所有快照都会自动覆盖并修复比分，也不表示现有哈希机制从未检测到相关问题。

这是**可控状态机模拟**：测试人为设置低血量和位置，并选择 host 两帧、client 一帧的更新分组；第二条路径还要求旧帧在学习期被接收且补发时仍在 host 缓存中。未运行完整客户端的学习倒数、实际 Steam 传输或真实多机，不能断言实机必发。问题不仅是临时哈希差异：在模拟中客户端将旧输入应用到了新回合，后续有真实状态分叉风险。应检查回合边界由哪个权威帧决定、配置完成时的序列锚点、待处理帧和重连/迁移共同语义；不能仅清空队列而不同时明确下一帧序号，避免引入缺帧。

## 已复现：凤凰点地输入被重复

`game-core/src/world.rs::PlayerInput.phoenix_order` 明确表示本帧**新的**点地指令。`net/src/lockstep.rs::HostLockstep::try_emit` 在 client 这一帧未送达新输入时调用 `held_input`；后者清掉施法、队列及停止等离散输入，却没有清除 `phoenix_order`，同时保留目标点。若最后一次输入带凤凰点地，缺新输入的连续帧会再次以新点地执行，可能重复叠加转向冲量或额外发弹。

这是权威帧内容错误，各端若都正常收到同一帧仍可能保持一致；本项本身不是已经证明的 desync。具体出现频率取决于输入采集、发送和包到达时序。主机自身 `last_local` 回退直接克隆整份输入，是否可能在真实调用路径缺本机输入需继续追踪。

测试 `audit_held_input_does_not_repeat_phoenix_order` 使用内存传输模拟发一次、下一帧无新输入；命令 `cargo test -p net --offline audit_held_input_does_not_repeat_phoenix_order -- --ignored` 失败，证实补帧仍有标记。该测试暂时忽略，待行为修复后启用。现有 `host_holds_continuous_input_when_client_silent` 只覆盖目标和施法，未覆盖此标记。

## 已复现：输入槽位缺少来源绑定

`HostLockstep::poll` 的 `Input`、`RoomState` 按包中的 `index` 找槽，并直接将来源写入该槽的 peer；该分支没有比对该来源是否属于槽位。内存传输测试 `audit_host_rejects_other_players_input_index` 模拟已登记 SteamID 100/200 的两个槽，ID 100 的来源依次发送索引 1 和 2，后者被接受并占用第二个 client 槽。测试 `cargo test -p net --offline audit_host_rejects_other_players_input_index -- --ignored` 失败，证实缺少该层校验；这是模拟 Steam peer，而非真实 Steam 网络。

同类风险还涉及 `PlayerReady`、`PlayerCfg` 的槽位更新，需分别核查；Steam 接收侧能获得远端 SteamID，且会自动接受会话请求，但目前尚未验证大厅、上层调用与 Steam 传输是否提供其他限制，也未做真实攻击或多账号验证。应在考虑重连、端点变化、迁移和旧 UDP 握手的前提下设计绑定，不要直接按目前 peer 一刀切，以免破坏归队。

`Leave` 也优先按包内 `identity` 查槽，未核对 Steam 来源：`audit_host_rejects_leave_for_another_identity` 模拟来源 SteamID 100 发送 `Leave{identity:200}`，已登记的 200 槽被 `mark_dropped`，该忽略测试单独运行失败。`ReconnectReq` 同样优先用包内身份找槽并更新 peer，`PauseReq` 使用包内身份计额度；这两个分支的跨身份后果目前仍为静态风险。真实 Steam 会话的可达性和实际玩家体验没有实测，不应把模拟传输结果表述为已证实的线上攻击。

`poll` 中 `Takeover` 分支仅显式排除自身 Steam 身份，其他来源会使 host 标记 `superseded`；具体可达性、Steam 大厅 owner 校验是否在其他层完成仍待追踪。此处为静态风险，不等于已证明外部用户可导致退位。

## Steam 配置同步超时后的迁移入口

静态追踪发现一条条件明确的卡住路径：学习倒计时结束后，客户端阶段转为 `Fighting`，`net_cfg` 设为 `ClientWait`（`client/src/main.rs` 的学习期结束分支）。此后战斗期每次 update 先处理 `ClientWait`，在未收到 `PlayerCfgAll` 时直接返回。等待达到 15 秒后，该分支记录“进入迁移探测”，设置 `steam_migrating = true` 并重置迁移计数，但没有清除 `ClientWait`，当帧也直接返回。下一次仍先进入 `ClientWait`；只要持续收不到配置且没有其他状态改变，就会重复等待及超时，无法走到其后的 `poll_steam_migration`。超时日志因此不能单独证明迁移探测真的运行了。

例如房主在客户端进入配置同步后、成功下发 `PlayerCfgAll` 前退出或断线，可能满足这一条件；窗口有多长、真实 Steam 中能否稳定撞到，以及其他运行时状态是否改变结果，尚未通过完整 Game 或 Steam 实机验证。如果迟到的 `PlayerCfgAll` 被接收，或者用户退出对局，持续等待的前提便不成立。本条是基于当前分支顺序的静态结论，不是已经实机复现的故障。

进一步追踪两个边界：学习期已检测到迁移、正在归队、本端 Steam 离线或已暂停时，`steam_learning_paused` 会冻结倒计时，因此不能认为“任何学习期断线”都会进入上述路径；需要断线发生得足够晚，或尚未触发这些保护。房主在 `HostGather` 收齐配置后还要连续等待 `HOST_CFG_SETTLE_TICKS`（15 次 update）才广播配置，为该窗口提供了具体代码依据，但不能据此计算真实发生概率。

另一个后果是：如果超过 15 秒后 `PlayerCfgAll` 最终到达，客户端会应用配置、调用 `teardown_round_end`、将 `net_cfg` 设为 `Idle`，这些步骤没有清除此前置位的 `steam_migrating`。因此下一次进入战斗客户端分支时会执行 `poll_steam_migration`，先探测原房主并尝试通过定向快照恢复，而非直接正常推进。房主仍在且快照恢复成功时可以清除迁移标记，实际停顿或结果尚待端到端测试；不能把这个迟到配置分支等同于永久卡死。`recv_cfg_all` 还会消费并忽略非配置消息，意味着等待期间到达的其他消息不一定能留给后续迁移流程，但不同消息是否在该窗口出现仍需具体验证。

网络层反例 `audit_cfg_wait_preserves_host_leave`：客户端先上报在场使 host 登记 peer，再调用实际的 `HostLockstep::broadcast_leave`。对照组直接用 `step_frame` 收到 Leave；实验组先执行配置等待的 `recv_cfg_all`，再执行 `step_frame`，取不到离开通知。单独运行 `cargo test -p net --offline audit_cfg_wait_preserves_host_leave -- --ignored` 对照通过、实验组按预期失败（得到 `None`）。`leave_match → broadcast_steam_leave → broadcast_leave` 证实游戏内房主主动离开确实使用此广播，不需要假设玩家伪造包；但广播为尽力发送，测试没有证明 Steam 实际退出通知一定送达或恰在此窗口到达。崩溃/强制结束进程也不走此主动离开路径。探针默认忽略，表示期望尚未实现。

### 历史三机日志线索（2026-10-17，具体构建未知）

`logs`、`logs_2`、`logs_3` 分别有 266、112、78 份 `console*.log`。用日志内相同大厅编号和玩家身份可将下列三份关联为同一场，而不是单凭文件名时间猜测：

- `logs/console-menu-full-20261017-003658.log` 第 79–81、99–122 行：原房主菜单离开、重新加入、快照恢复后进入 `ClientWait`；其后多次打印仍在发送配置（如第 664 行）。
- `logs_2/console-menu-full-20261017-003706.log` 第 50–53、86–88 行：另一个客户端在学习期收到房主离开并迁移，后来进入 `ClientWait` 并收到三人配置。
- `logs_3/console-menu-full-20261017-003710.log` 第 57–64、193–230 行：另一端学习期接管，之后作为房主收齐并广播三人配置。

这些记录支持“历史实机确实曾发生迁移/归队后某端长时间配置等待”，也说明不能把这次案例简单说成“房主在等待配置期间才离开”：原房主先在学习期离开，随后又归队。日志中未检索到当前 `ClientWait 超时` 文字；提交 `85f54c3` 的时间为 10 月 17 日 13:42，而该组文件名为当天 00:37 左右，按时间推测是超时修复之前的测试，但日志未嵌入构建哈希，机器时钟或构建来源也不能完全核实。该案例不能证明当前 15 秒分支已经实机触发，也不能仅凭未出现超时日志证明后续版本不会触发。日志含 SteamID、房间信息，分享前注意范围。

更正时序判断：三台的这些关键行大多没有可直接对齐的时间戳；仅凭各自文件内顺序，无法确定新房主广播配置与归队端进入 `ClientWait` 谁先谁后，不能认定某一包丢失就是旧案例的原因。旧方案 `91ba76f` 已为“归队快照切换到战斗后仍继续跑学习分支”增加阶段检查，现行代码仍有该检查；但本案例记录了学习倒数重新对齐，不能只凭相似的等待现象断言两者根因相同或该修复覆盖了本案例。

另做网络层时序探针 `audit_rejoin_preserves_config_broadcast_before_snapshot`：已登记 peer 的 host 先广播配置，归队端扫描快照时消费该配置；host 再响应重连请求并发送快照，归队完成后配置已取不到。快照使用真实序列化的世界和剩余 0.01 秒的学习期 meta，恢复后用真实 `tick_learning` 验证可进入战斗阶段。单独运行 `cargo test -p net --offline audit_rejoin_preserves_config_broadcast_before_snapshot -- --ignored` 按预期失败。此测试仍未驱动完整 Game 的配置状态或真实 Steam 传输。

现行代码提供了旧学习快照的实际来源：学习期 host 每次网络 tick 保存学习期快照；进入 `HostGather` 及广播本轮配置时没有同步更新该快照。此后战斗期通常要等 `host_frame_count` 到下一个 30 的倍数才保存战斗快照；若期间暂停、未产帧等，墙钟窗口可能不同。`host.poll` 在 HostGather 和战斗期会处理 `ReconnectReq` 并回复当时保存的快照。配置同步完成时当前代码只广播一次 `PlayerCfgAll`，重复收到上报不会在普通战斗分支再次触发配置广播。

这些代码使“广播后回复旧学习快照”有明确机制，但完整路径仍需满足归队端已被登记为广播目标、配置被扫描先消费、旧快照被接收并推进到等待状态等条件，也要核实其他包与真实 Steam 传输是否改变结果；不能认定上述历史日志的根因。现有 `91ba76f` 的检查只覆盖快照直接切换到战斗相位后继续运行旧学习分支，不足以凭这一检查排除本探针中**快照本身仍为学习相位**的情况。

历史 `HOST_MIGRATION_LEARNING_PLAN.md` §17.8 描述的 15 秒兜底意图与当前控制流不一致；测试方案见 `STEAM_THREE_ACCOUNT_TESTS.md` S7。后续修复需同时考虑配置同步、迁移、旧配置包及恢复基线，不能仅凭日志修改超时时间。

### 在线客户端仍在学习时收到开战配置（2026-11-13）

与上一节归队交错的区别在于三人均可在线。A 已进入 `HostGather` 并完成首次清队列；B 已进入 `ClientWait`；C 的学习倒计时稍晚，购买使 `steam_learning_net_tick` 发出变化后的 `PlayerCfg`。若此上报在清理之后被 A 收到，学习期上报和最终上报采用同一种消息。A 的 `all_cfgs` 只检查所需槽位已有配置；连续 15 次 update 等待期间也没有检查 C 已离开学习页或各配置内容持续不变。收齐并等完即可广播一次 `PlayerCfgAll`。各端独立倒计时，同轮快照仅在剩余时间偏差超过 3 秒时校正；窗口长短取决于实际 update 和消息到达时刻。

若此时 C 仍执行学习期的 `pump_learning`，它读走全量配置并落入默认分支，调用方只得到“收到过房主消息”；即使 C 在同一次 update 稍后进入 `ClientWait`，`recv_cfg_all` 也取不到已消费的广播。B 若先进入配置等待则可以取到。C 后续重复上报个人配置，已开战的 A 没有因此重发本轮全量配置的常规分支。若 C 的购买早于 A 清队列、清理后未再上报且仍在线，则 A 还会等 C；若配置广播直到 C 切换后才被它读取，则能正常开战。这两种对照限制了实际触发条件。

**本轮离线证据。** 用当前 `net` 库做一次性三端内存对照，保序投递，每端以不同的 Steam 类型模拟身份运行。A 清理后收三份标记配置，在 15 次检查中 B 重报而 C 没有重报，A 始终收齐；同一次广播，B 直接 `recv_cfg_all` 取齐三份，C 先 `pump_learning` 返回 true，再 `recv_cfg_all` 返回 None。该探针使用标记字节并人工安排各端阶段，验证接收分支，不含真实购买编码、完整 Game 倒计时或 Steam 传输，未纳入常驻测试。后续最有区分度的检查是驱动 Game，使 C 在 A 清理前后分别购买、在广播前后分别进入等待，记录发送、读取和开战各自的阶段。无需人为断网。

### 三端都收到开战配置，最后一笔卖出仍可回滚（2026-11-13）

正常三人首局，C 用默认的 20 金买一级速度靴，剩 15 金；在学习期最后一次 update 卖出，应有 19 金、空背包。关键是两个独立时刻：A 最后一次读取个人配置，与 C 第一次读取开战广播。若 A 在最后一次收包时只有买靴版本，C 随后卖出、上报并结束学习，而全量广播直到 C 进入 `ClientWait` 才被读取，三端都能开战，C 却重新得到已卖出的鞋并回到 15 金。若 A 最后一次收包读到了卖出版本，则三端均保留 19 金和空背包。这两条路径均无需掉线、换主或消息乱序。

- **实际调用顺序。** `Game::update` 在学习分支先处理商店按键/点击，`shop_confirm` 修改档案和本地角色；然后 `steam_learning_net_tick` 发变化后的个人配置并运行 `pump_learning`，最后 `tick_learning` 可在本次 update 结束学习。房主在 `HostGather` 依次 `poll → poll_cfg → all_cfgs → collect_cfgs → broadcast_cfgs`；稳定等待计算的是连续收齐的 update 次数，同一槽位的一份中途配置就能满足条件。C 下一次在 `ClientWait` 重发个人配置，然后读取房主**已经生成**的广播。`apply_player_cfgs → PlayerConfig::apply_to` 同时覆盖金币和物品，`teardown_round_end → apply_profile_sync → reset_round` 将鞋的移速加成也带入战斗。房主后续收到重发包不会改写已经发出的这份广播。
- **可重跑的对照。** `cargo test -p net --offline audit_final_learning_sale_survives_config_collection -- --ignored`。默认经济、真实买卖和配置编解码，三端内存邮箱；人为设置 C 最后剩余 0.01 秒，对调最后一次房主收包与卖出上报。两组均让 C 在等待时收到全量配置。先收到卖出时三端均为「19 金、无鞋、无移速加成」；后收到时三端均为「15 金、有鞋、有移速加成」。后一组在 `AUDIT_FINAL_LEARNING_SALE` 断言失败。此探针走到配置回灌后的世界重置，未推进首个战斗帧或驱动 GUI、完整 Game、真实 Steam。
- **对设计的约束。** 开战检查要同时对照玩家最后成功的操作、房主采纳的配置、各端实际应用的结果。单看三端一致会漏掉这次回滚；单让学习页缓存提前到达的广播，只能解决上一节的接收问题。若设计选择提前关闭商店，玩家应能看到哪一笔操作赶上截止；若商店仍接受操作，开战配置应体现该交易。

## Steam 迁移和归队：同步指令的来源

`ClientLockstep::apply_resync` 接收 `Packet::Resync` 时丢弃 `from`，无论来源是否为当前 host 都会清空 pending 并修改期望帧号。`audit_client_ignores_resync_from_non_host` 使用内存传输及模拟 Steam 身份（旧 host 100、新 host 200），模拟旧 host 的 `Resync(seq=77)` 在切换到新 host 后到达；该函数错误地应用了它，单独运行 `cargo test -p net --offline audit_client_ignores_resync_from_non_host -- --ignored` 失败。Steam 迁移和归队路径调用此函数；这证明传输无关状态机缺少来源校验，不证明真实 Steam 中旧包或第三方包的发生概率。修复需考虑 host 迁移期新旧 peer 的明确切换边界。

## 学习期非房主快照污染迁移缓存

`ClientLockstep::step_frame` 对非当前 host 的快照直接忽略，但 `pump_learning` 中非 host 快照只打印一次警告，之后仍无条件赋给 `latest_snapshot`。`audit_learning_ignores_non_host_snapshot` 使用内存传输将非 host 的 seq 99 快照注入学习期，断言缓存为空失败，确认该包进入了 `cached_snapshot`。这不是 Steam 真机测试。

`steam_do_takeover` 会用 `newer_snapshot(cached, own)` 按 seq 选择接管快照，seq 相同也优先缓存；`HostLockstep::takeover` 再使用缓存及 fallback 同样比较。`audit_learning_non_host_snapshot_not_used_for_takeover` 进一步以可解码的真实 World+Meta 快照模拟两份同为 seq 42 的基线：本地玩家 HP=100，非 host 快照 HP=10；执行 `pump_learning` 和 `HostLockstep::takeover` 后，新 host 选到 HP=10 的快照，断言失败。这证实了网络状态机内的传播链；`steam_do_takeover` 的实际 Game 调用、真实 Steam 报文来源及学习期购买仍未端到端验证。若快照无效，`steam_do_takeover` 还忽略 `apply_snapshot_world` 的失败返回，这一点为静态路径分析。

补充 `audit_takeover_rejects_undecodable_cached_snapshot`：用第 64 次死亡后的可解码快照作为新 host 本地基线，再用第 65 次死亡后、推进至 150 帧周期边界的不可解码快照模拟旧 host 广播。内存传输将后者缓存在 client，模拟 `steam_do_takeover` 按序号选取、尝试解码并接着调用 `HostLockstep::takeover`：本地世界没有替换，新的 HostLockstep 却保存了不可解码的较新快照并采用其帧号；测试在 `AUDIT_TAKEOVER_INVALID_SNAPSHOT` 按预期失败。测试中的旧快照、本地帧序、广播和掉线时序均为受控布置，未运行完整 Game/Steam 或让其他客户端真正接收；真实 `steam_do_takeover` 后续会广播选中的快照是静态代码观察。修复时需要确保选中的世界、档案、帧号与对外广播来源一致；不能仅把帧号调回旧值而忽略可能缺失的权威帧及身份信息。

**即使缓存来自合法房主，同帧号也不能代表购买内容相同。** 学习期不推进模拟帧，host 快照反复使用同一个 `next_seq`；client 的购买先修改本地档案，随后变更上报，host 应用后才广播聚合快照。假设 B 已购买物品，而 host 尚未处理 B 的配置，或已处理但新聚合快照尚未到达 B；此时 B 保存着同一帧号的旧 host 快照。若房主中断且 B 恰好接管，并且缓存 seq 与 B 的 `expect_seq` 相等，`newer_snapshot(cached, own)` 会选择缓存，随后 `apply_snapshot_world` 用旧快照覆盖 B 的世界与档案：该次购买及对应金币可能回退。其他人迁移时若应用了落后的聚合快照，也有类似覆盖风险；但必须实际应用那份落后快照，不能推广为所有迁移都会丢购买。

新增 `audit_learning_takeover_preserves_local_purchase_at_same_seq`，将这一特定链路推进到三人核心和网络层：学习期先从当前 host 接收 seq 42 快照，玩家 1 使用 `buy_item` 购买鞋子，初始金受控设为 100，购买后为 95；本地序列化快照能还原鞋子与余额。模拟 host 在更新被接纳/新聚合快照到达前中断，新 host 按客户端同样的顺序择取缓存、解码并接管，得到旧档案：无鞋子、金币回到 100；此时从覆盖后档案重新生成并编解码的 `PlayerConfig` 也不含鞋子。测试按 `AUDIT_LEARNING_PURCHASE_ROLLBACK` 预期失败；消息到达及中断时序由测试安排，未运行完整 Game、真实 Steam 或验证真实界面。该例不代表所有同帧快照都应一律优先本地，因为本地档案可能缺其他玩家的更新。

正向对照 `learning_same_seq_snapshots_can_hold_complementary_purchases` 用三名玩家及真实 `buy_item`、`PlayerConfig` 编解码、World+Meta 快照：C 的购买通过配置应用到房主档案并进入缓存；B 收到缓存但其本地档案仍是原状态，随后 B 自己购买。在相同 seq 42 下，缓存含 C 的鞋子和余额 95、B 的余额 100；本地快照含 B 的鞋子和余额 95、C 的余额 100。因此两个快照都能解码，但完整选缓存会遗漏 B，完整选本地会遗漏 C。测试中将 B 的配置覆盖到缓存后，两人的鞋子与余额均保留，序列化往返通过；这是特定受控例子的可行合并，不能证明直接按玩家覆盖能普遍正确处理确认状态、旧配置、断线玩家、身份变化或比赛成绩，也未运行真实 Game/Steam。即使迁移时选到旧资料，其他玩家后续上报也可能在条件满足时补回，测试不推断实机最终必然丢失。

`audit_restored_client_config_does_not_undo_host_purchase` 补充接收端反例：三人核心/内存网络中，B 买鞋并上报，host `poll → drain_new_cfgs → PlayerConfig::apply_to` 后确实持有鞋子、余额为 95；测试再让 B 从购买前的真实快照恢复，按正常编码上报当时的旧配置，host 同样处理后鞋子消失、余额回到 100。两次上报在测试中按发送先后交付，无需假设 Steam 可靠消息乱序；旧快照被客户端采用是人为安排，未驱动真实 Game、迁移/归队或 Steam，因此实际出现窗口及后续是否被其他配置修正尚待验证。`PlayerConfig` 的编码格式版本并非玩家操作的递增版本，host 当前按收到的内容覆盖；将来需要区分恢复造成的旧状态和真实的卖出/重新配置，不能仅以物品减少或金币增加判断配置过时。

正向对照 `learning_config_preserves_intentional_item_sale` 在相同三人配置上使用真实 `buy_item` 和 `sell_item`：B 从 100 金买鞋后 95 金、卖出后 99 金；两次都经内存传输及 host 配置接口应用，最终快照解码后无鞋、余额 99，测试通过。旧快照回退与正常卖出在当前例子中具体余额不同，但都有物品减少、金币增加；不应据此扩展成可通用判断新旧配置的经济规则。本对照未运行完整 Game 或 Steam。

客户端学习期发送配置只在 `steam_last_sent_cfg` 不同时尝试一次，并在调用 `send_cfg` 后直接记录为已发送；Steam 传输通常将暂时发不出的消息放入有限补发队列并返回 `Ok`，不等于 host 已应用。迁移后配置同步 `ClientWait` 会重复发送当前档案，所以正常条件下可能补上**仍保存在本地**的配置；若旧快照已覆盖档案，按该档案重新生成配置不能恢复之前的购买，前述测试验证了配置本身的内容，但没有驱动完整 ClientWait。`newer_snapshot_prefers_larger_seq` 通过但只覆盖序号不同；真实 Game/Steam 的窗口、成功率和其他恢复路径待验证。未来设计需考虑操作确认、迁移基线与各玩家配置合并，不能简单一律选择本地快照：它可能缺少其他玩家更新或权威结算。

新增 `audit_learning_retarget_resends_unacknowledged_config`：使用真实购买/配置编码和内存锁步，传输桩模拟第一次配置发送返回 `Ok` 但未在旧 host 接收（例如仍在队列、对方已中断）；按客户端“只在配置变化时发送并记录上次字节”的规则模拟继续学习及重定向，配置不变时没有再次发送，新 host 侧因此没有收到该次配置。随后测试显式执行一次如 `ClientWait` 的重发，网络 host 立即能收到，最后在 `AUDIT_LEARNING_RETARGET_CFG` 处按预期失败。此测试只模拟 Game 调用逻辑，并复用内存链路代表迁移前后的接收端，未证明实际 Steam 一定丢包、换主后一定走到这一状态或完整 ClientWait 必然成功；如果本地档案已被旧快照覆盖，重发也只能发覆盖后的内容。`steam_last_sent_cfg` 在现有重定向路径没有因 host 改变而清空是静态代码观察；记录“已发送”不能证明新 host 已接纳对应配置。

学习期还有不同的输入门控：迁移/归队/Steam 离线会冻结倒计时，但不必然冻结购买输入；在尚未暂停且菜单关闭时，遮罩下的键盘或点击可能仍修改本地档案。迁移分支不会执行普通学习期 cfg 上报，随后若应用落后快照又可能覆盖这次操作；需具备有效选中项、足够金币及相应快照时序。详见 `CURRENT_AUDIT.md`“学习期商店操作与提示”，尚未驱动完整 Game 或 Steam。

`pump_learning` 的 `StateHash` 分支也未验证来源：`audit_learning_ignores_non_host_state_hash` 确认非 host 的哈希能被缓存并通过 `take_state_hash_for` 取出。其是否能在实际阶段切换时造成误报，需要模拟同 seq 的真实哈希时序，不能直接推断线上必然误报。

## Steam 主机迁移：未恢复快照即结束的兜底路径

`client/src/steam.rs::poll_steam_migration` 的阶段 B 先调用 `finish_migration_with_snapshot` 扫描目标来源的定向快照；它会跳过 `your_index==0xFF` 的广播快照，但缓存 `Takeover`。如果未拿到定向快照，后续兜底取缓存的 `Takeover`，将 `expect_seq` 设置为接管基线，再尝试 `recv_snapshot`。这次读取无包、读取失败、快照因阶段被跳过或 `apply_snapshot_world` 返回 false 时，代码仍清除 `steam_migrating` 并宣称恢复。

例如同一批次只有新 host 的 `Takeover` 加广播快照：前面的定向扫描会缓存前者并消费跳过后者，兜底可能因此没有快照可恢复。若本地 World 恰好已等于新基线则不会造成问题；若不等，却已把帧号改成新基线，后续存在分叉或状态错位风险。广播快照还不含定向索引，不能保证纠正本端索引。当前是静态调用链分析，未通过完整 Game/Steam 延迟注入或真机复现；需要构造消息到达顺序、不同世界基线和索引变化的测试，并验证「成功解包、设置正确索引、应用同一基线」后才退出迁移。

此外，`apply_resync` 扫包时会丢弃非 Resync 包；阶段 B 的扫描也会丢弃部分其他包。哪些情况下丢失后仍有重发或兜底需要单独验证，不能只按注释推断可靠性。

## Steam 定向快照和帧号没有原子提交

`finish_migration_with_snapshot` 收到定向 `Snapshot { seq, your_index, ... }` 后，先调用 `cli.apply_resync(rcv).ok()`，再尝试解包 World；它既不检查 `apply_resync` 是否真的找到 `Resync`，也没有以收到的 `Snapshot.seq` 调用 `set_start_seq`。随后即使 `apply_snapshot_world` 返回 false 也会清除迁移状态并返回 true。`client/src/main.rs` 的战斗期与学习期 `steam_rejoin_handshaking` 也忽略 `apply_resync` 的返回和 `apply_snapshot_world` 的布尔结果，然后结束握手。

host 按顺序发送快照和独立的 `Resync`；如果接收快照后该帧 Resync 尚未到达、被其他扫描消费或不可用，代码路径允许世界与帧序没有用同一个 seq 对齐便退出恢复。反过来 Resync 先应用而快照解码失败，也可能留下旧世界与新帧序。各步骤的具体到达顺序及线上表现需 Steam 仿真/实机验证；静态代码可确认缺少成功门控，不可据此断言每次重连都会失败。应验证快照来源、解码、定向索引以及绑定的基线号作为一个事务，并审查学习期与战斗期调用点。

新增受控网络层反例 `audit_rejoin_invalid_world_does_not_advance_frame_baseline`：先按上一节受控条件推进真实三人世界，64 次死亡后的快照可解码，第 65 次死亡后由真实编码器生成的快照无法解码，但 meta 可单独读取；继续推进到第 15600 帧（150 的倍数），再经内存传输依次收到定向快照及对应 Resync。模拟 Steam 归队调用顺序，先成功执行 `apply_resync`，再尝试解包世界；世界仍是旧状态，而期望帧号由 0 变为 15600，测试在 `AUDIT_REJOIN_INVALID_WORLD_BASELINE` 按预期失败。此前版本取第 65 次死亡刚发生的 15489 帧；当前测试推进到与 Steam 周期广播间隔一致的帧数，以便与接管测试复用。这是测试自行构造的帧序和时间，并不证明完整客户端恰在该时刻广播。单独读取 meta 成功不能证明 world 有效。

同一测试还模拟归队分支在解码失败后调用 `set_my_index`：人为设置旧世界为两名玩家、原网络索引 1，定向快照携带索引 2；随后实际发出的 `Input` 包使用索引 2，而旧世界仍只有两名玩家。此例用于检验调用组合，旧世界人数和索引为测试构造，不证明实际归队时必然不匹配。真实 `Game` 两个归队分支还会写 `steam_my_index` 并结束握手；这是静态调用链，并非测试直接运行了 Game。上述测试连接了核心快照与网络层调用顺序，但没有驱动 Steam、GUI 或后续帧恢复；死亡、位置、缩圈和报文时序受控，不代表实际对局必发。

2026-11-11 增加网络层场景 `audit_rejoin_snapshot_without_immediate_resync_stays_unaligned`：先收到 `Snapshot(seq=77)`、本次 `apply_resync` 尚无包时，它返回 false，客户端期望帧仍为 0。命令 `cargo test -p net --offline audit_rejoin_snapshot_without_immediate_resync_stays_unaligned -- --ignored` 失败。该测试复现调用组合与帧序现象，快照字节是占位数据，未运行 Steam `Game` 和实际世界反序列化。SteamTransport 对普通发送使用可靠消息且尝试维持 FIFO，但“可靠有序”本身不保证两个独立消息一定在同一个游戏 update 都已可读；仍需真实传输/消息队列验证。

`audit_rejoin_rejects_resync_for_different_snapshot` 模拟同一 host 按顺序发送广播快照 seq 150、定向快照 seq 180、Resync seq 180；`rejoin_step` 返回广播快照，`apply_resync` 扫过并丢掉定向快照后将期望帧改成 180，而调用层没有比较二者。测试使用占位快照与内存传输，单独运行失败；上述顺序符合广播与定向应答的发送形式及同一来源 FIFO，但要出现仍需旧广播快照在进入归队时保留在接收队列。是否实际发生、发生概率如何，目前没有 Steam 证据。

`audit_rejoin_mismatched_baseline_diverges_with_real_world` 再以真实 `World + MatchState` 构造 seq 150 广播快照及 seq 180 定向快照，按上述顺序注入两者和 Resync，然后两边应用同一帧 180；两边 `state_hash` 不同，断言失败。它证明该输入时序下分叉是实际的世界状态差异，而非仅编号不同；队列状态由内存测试人为构造，尚无 Steam 实机概率证据。此前 `world_ser::roundtrip_preserves_shrink_progress_across_peers` 为匹配快照的续跑提供正向测试。

补充：`rejoin_step → recv_snapshot` 接受当前 host 的任意 `Snapshot`，包括周期广播的 `your_index=0xFF`；两个 `steam_rejoin_handshaking` 调用点仅在索引不为 0xFF 时更新索引，但不因此等待定向快照。若一次归队前后索引确实变化，先收到广播快照可能保留旧索引；是否可在当前迁移/重连流程实际发生仍需场景确认。该路径与 `finish_migration_with_snapshot` 明确拒绝广播快照的规则不一致。

`audit_rejoin_waits_for_targeted_snapshot` 用内存传输先送一条 `your_index=0xFF` 广播快照，调用 `rejoin_step` 后立即获得 `Some` 而不是继续等待；单独运行该忽略测试失败。它证实网络层返回行为，但未运行 Steam UI/归队状态机，且要求等待定向快照是对调用方恢复需求的期望，不代表此通用 API 的所有用途都应无条件拒绝广播。

## 不满员开局时的房间槽位与世界索引

`HostLockstep::set_participants` 支持稀疏原始槽位，并通过 `orig_to_new` 把权威帧索引压缩；例如房主原槽 0 和另一玩家原槽 2 开局，世界索引分别为 0 和 1。但 `poll` 处理重连请求时，定向快照的 `your_index` 来自 `client_indices[c]`，即原始槽位 2。模拟 Steam 身份的测试 `audit_sparse_reconnect_snapshot_uses_world_index` 构造该情形，收到的是 2 而不是世界索引 1；单独运行 `cargo test -p net --offline audit_sparse_reconnect_snapshot_uses_world_index -- --ignored` 失败。

Steam 客户端重连处理把这个值同时写入 `cli.set_my_index` 和 `steam_my_index`，后者用于本地世界角色选择；因此若上述稀疏参与集保持到重连时，存在控制/显示索引错位的风险。当前只验证了传输无关状态机和调用链，尚未用真实 Steam 不满员建房→掉线→归队复现。

注意上行包的索引仍由 host `slot_of` 按**原槽位**解析：不能只把返回值改为压缩索引、再同时传给两个字段，否则可能修正世界索引却破坏上行槽位。修复前应明确房间槽、世界索引、迁移后槽位的映射及协议语义，覆盖原房主及非零房主迁移场景。

2026-11-11 对真实入口的追踪：Steam 大厅用 `LobbyPlayerTable` 按 SteamID 给当前成员分配连续槽位，但 host 在 `steam_lobby_update` 按 `present_mask()`（每个槽是否有 `latest_input`）生成参与掩码，并支持未满员、当前在场者已就绪时手动启动。如果某次启动时槽 1 无有效在场输入而槽 2 有输入，`[false,true]` 可以进入 `set_participants`；成员表本身连续并不保证此掩码连续。不过目前没有真实日志证明该时序发生或概率，成员加入离开后的 roster 更新与缓存清理仍需验证。首局配置同步在 client 侧把 `steam_my_index` 转成世界索引，而 `ClientLockstep.my_index` 继续用于上行原槽位；归队时却将一个 `your_index` 同时写入两者，进一步确认它们在稀疏参与集下有不同语义。主机迁移接管后使用世界索引重建 `client_indices`，修复方案还必须覆盖这一变化。

同一索引差异还影响**局间学习期的购买快照**：host 的 `drain_new_cfgs` 返回 `client_indices[c]`（原槽），`steam_learning_net_tick` 却把它直接交给 `apply_player_cfgs` 按世界 `profile.player_id` 查找。稀疏场景中原槽 2 已映射为世界玩家 1 后，host 找不到 profile 2，学习期聚合快照可能漏掉该玩家的新购买，影响掉线/迁移时恢复；正常下一轮配置汇总 `collect_cfgs` 另有 `orig_to_new`，不能据此说每次正常开局都必然丢失。`audit_sparse_learning_cfg_uses_world_index` 模拟参与掩码 `[false,true]`，原槽 2 发配置后增量结果仍标为 2（期望世界索引 1）；单独运行该忽略测试失败。该测试验证网络层索引，不是完整 Steam 购买/迁移实机。

**三人参与时可能覆盖另一名玩家。** `audit_sparse_three_player_learning_purchase_owner` 建立四人容量房间，原槽 0、2、3 参与，原槽 1 无参与输入，对应世界角色 0、1、2。原槽 2 的玩家用默认开局 20 金购买一级速度靴，按当前学习期 `drain_new_cfgs → apply_player_cfgs` 的索引传递方式，实际写入世界角色 2。该角色从 20 金、无物品变为 15 金、有靴子，真正购买者角色 1 仍是 20 金、无物品；断言在 `AUDIT_SPARSE_PURCHASE_OWNER` 失败。正常开战时 `collect_cfgs` 使用映射，这是学习期增量聚合路径的受控对照，并不证明每次开战都会把两人配置弄错。

探针用模拟 Steam 身份、真实 HostLockstep、真实购买与 PlayerConfig，客户端 `apply_player_cfgs` 按当前函数的按 `player_id` 查找方式镜像实现。参与掩码和调度人为设置，没有启动完整 Game 或真实 Steam；真实概率需验证。参与者标识、房间槽和世界角色映射必须与配置版本和确认一起处理，避免正确版本落在错误玩家名下。换主后 `client_indices` 的含义会变化，归队的上行索引也不能未经核对与世界索引共用。

**快照与最终汇总对照。** 同一探针将错误档案打包成 World+MatchState，通过 host 实际广播，购买者的学习期网络入口缓存并成功解码；缓存中角色 1 仍为 20 金、角色 2 为 15 金。用该缓存作为接管来源建立新 HostLockstep，新 host 的基线快照保留了同样的错误。另行让房主和另一客户端提供各自正确配置，`collect_cfgs` 将原槽 2、3 正确映射到世界 1、2，两人配置均正确。这两项是同一受控探针内分别检查的路径，后者假设双方仍拥有并上报正确配置；若先应用错误快照覆盖了本地档案，不能直接推断重新上报就能纠正。接管探针没有调用完整 `steam_do_takeover` 或驱动 Steam。

**覆盖后再上报的对照。** 同一探针让购买者作为新 host 选取该缓存，另一玩家重定向并发送真实网络层 `ReconnectReq`，新 host 实际回送带世界索引 2 的定向快照与 Resync；快照成功解码且仍含错位档案。测试按恢复后的角色 2 档案生成配置并上报，接管者按同一快照的角色 1 档案设置本地配置，`collect_cfgs` 收齐后角色 1 仍为 20 金、无靴，角色 2 仍为 15 金、有靴。上段正向对照则从两人各自保留的正确本地档案上报，结果正确。

代码层面，`steam_do_takeover` 会尝试将所选快照整体应用到新 host；其他玩家处于迁移阶段时会向选出的 host 周期请求重连，并在定向快照解码成功时替换 World+Meta。学习期普通接收广播快照只缓存，不能说收到广播就立即覆盖本地。此测试实际使用内存网络完成定向请求、快照及 Resync，受控安排两人的接管、重定向和配置上报，未驱动完整 Game/Steam。实际参与者索引、丢包、后续购物及快照选择仍可能改变结果。

## 分歧检测的到达时序缺口

host 在 `try_emit` 广播帧、执行本地模拟后才周期性广播同序号的 `StateHash`（`client/src/main.rs`）。Steam client 推进该帧后只在当次调用 `take_state_hash_for(last)`，`NetLink::step_frame` 也是同样做法；它们没有保存该序号的本地哈希供稍后比较。如果权威帧先到并已被消费，而哈希之后才到，网络层会缓存该旧哈希，但后续调用只查询新推进帧的序号，因此这一次比较可能永久错过。丢包也会让对应比较缺失；不能把没有 DESYNC 日志视为所有帧已验证。

`audit_late_state_hash_detects_desync` 用内存传输先推进第 0 帧，再送入刻意错误的第 0 帧哈希和第 1 帧；`NetLink` 返回 `None` 而不是预期的分歧帧 0。命令 `cargo test -p client --offline audit_late_state_hash_detects_desync -- --ignored` 已复现。Steam 主循环有同类代码，但尚未做 Steam 端到端延迟注入；故障本身不证明线上已经出现世界分歧。

## 局域网快照超过接收缓冲

`client/src/netlink.rs::NetLink::from_transport` 的接收缓冲固定 4096 字节；局域网重连时 `try_reconnect → recv_snapshot` 用同一缓冲，host 实际发送的是 `World + MatchState` 包。`audit_default_lan_receive_buffer_fits_world_snapshot` 以默认世界、默认配置、8 个技能槽构造完整包测得：2 人 4680、4 人 9026、8 人 17910、12 人 27050 字节，均大于 4096。命令 `cargo test -p client --offline audit_default_lan_receive_buffer_fits_world_snapshot -- --ignored` 因尺寸断言失败；在默认两人样本中重连快照已无法完整装入该缓冲。具体 UDP 超长接收表现及真实重连还需实测；包大小随对局内容变化。

Steam 主游戏路径多处采用 256 KiB 缓冲，以上数值不能直接证明 Steam 重连受同样的 4 KiB 限制。即使扩大缓冲，还要考虑 UDP 的单数据报大小上限和分片方案，不能仅依据单次默认样本证明上限足够。

### Steam 快照尺寸与失败队列

本机依赖 `steamworks-sys 0.13.0` 自带的 Steam SDK `steamnetworkingtypes.h` 定义单条发送消息上限 `512 * 1024` 字节；[Steamworks 官方网络类型文档](https://partner.steamgames.com/doc/api/steamnetworkingtypes?l=english)也给出相同常量。[`SendMessageToUser` 文档](https://partner.steamgames.com/doc/api/ISteamNetworkingMessages?l=english)将发送失败情况指向 [`SendMessageToConnection`](https://partner.steamgames.com/doc/api/ISteamnetworkingSockets)：消息过大可能返回参数错误。这里是接口和当前工程静态对照，具体 SDK 实际收发还未做三机验证。

Steam 客户端战斗、学习和归队主路径的接收缓冲为 256 KiB；`SteamTransport::recv_from` 对放不下的消息直接丢弃并打印 `DROP oversized packet`。`Packet::Snapshot` 在 world+meta 快照外还加 14 字节包头/尾，所以快照内容只要超过 262130 字节，整个包就超过 262144 字节接收缓冲。发送端可能允许的最大值高于客户端缓冲，不代表该区间内的消息一定能在 Steam 实际投递；如果成功到达，它仍会在本程序接收层被丢弃。现有 `snapshot_over_64kib_roundtrips` 测试只验证 70000 字节包的本地编码/解码，已通过，不覆盖 Steam 传输或 256 KiB 接收边界。`HostGather` 中另有 4096 字节 poll 和 2048 字节 drain；它们处理的消息方向和阶段不同，不能将其直接当作普通客户端快照接收上限。

对于单条消息超出 Steam 发送上限等可能持续失败的情形，`send_reliable` 将所有错误压成布尔值，`send_to` 会入队并返回 `Ok`；`flush_pending` 每次只尝试队首，失败就停止，同一 peer 的后续消息因此会被暂时挡住。队列达到 1024 条后会丢弃最旧项，包括可能失败的队首，之后是否恢复取决于后续发送与 SDK 状态；不能称其必然永久卡死。错误日志可能将各种失败笼统描述为会话尚未建立，也不记录具体错误类型。需区分永久性错误和暂时拥塞，再设计消息大小限制、发送失败处置及必要的分片/重同步，不能只加大接收缓冲。

历史日志的边界核对：在 `logs`、`logs_2`、`logs_3` 共 456 份 `console*.log` 中匹配到 8071 条 `recv Snapshot N bytes`，最小 3193、最大 6985 字节，没有超过 256 KiB 的记录。这只能说明这些旧日志中**有记录的接收样本**远低于限制；旧构建和场景不明，缺失日志或未经记录的发送不在统计内，无法证明当前版本所有繁忙对局都达不到阈值。

## 测试基线和限制

- `cargo test -p net --offline -- --test-threads=1`：60 通过、2 失败、1 忽略。失败的两个为真实 UDP 握手测试 `handshake::tests::join_dedups_by_stable_identity` 与 `poll_join_dedups_peers_and_acks_all_clients`，后者本次未接到 JOIN；同次 `lockstep_over_udp_reaches_identical_worlds` 通过。失败原因尚未隔离，不能据此断定 Steam 或实际产品失效。
- `client` 的 `netlink::tests::reconnect_after_drop_via_snapshot` 单独运行在掉线**之前**断言失败。测试每轮调用非阻塞接收后立即比较两个世界，但 host `try_emit` 固定产帧，client 可以尚未收到该帧；因此该断言也可能比较不同帧，现阶段尚未判定是测试时序还是产品缺陷。测试未走到重连阶段，不可把它说成重连验证失败。
- 之前 workspace 测试有其他真实 UDP 测试长时间未结束并被中止，尚无完整基线。上述测试使用本机环回，并非 Steam 真机测试。

## 确定性范围

凤凰转向的 `f64::powf` 是已识别风险；核心模拟还存在运行时浮点运算及 `f64::sqrt`（例如 `world.rs::shrink_arena`、多项技能半径）和 `f64` 状态，不能仅凭使用定点数就保证跨平台完全一致。浮点操作不必然产生分歧；应基于支持的平台、工具链和实际输入进行跨构建逐帧哈希比较，并逐项评估转换边界。当前没有证据表明这些位置已经造成线上分叉。

新增 `game-core/examples/determinism_probe.rs`：固定种子、两名角色、冰面及凤凰点地输入，输出 600 帧中每 100 帧的世界哈希。11-11 在同一台 `x86_64-pc-windows-msvc`、Rust 1.88.0 上分别运行 `cargo run -q -p game-core --example determinism_probe --offline` 和加 `--release` 版本，初始及六个检查点全部相同（第 600 帧 `bd1040a32d444d47`）。这只覆盖一个场景、同平台同工具链的 dev/release 构建；未验证跨平台、不同编译器、Steam 网络，也不证明 `powf` 所有输入安全。更换代码或协议后哈希改变可能是正常行为；必须在相同源码、种子及输入下比较。

待检查：主持者无新本地输入的回退、序列号和快照在迁移/重连边界的单一权威、包来源与槽位绑定、丢包/乱序及真实 Steam 行为。旧文档的实机通过仅代表当时构建和场景。

## 远程可完成的后续工作

1. **恢复事务**：先把快照来源、解码成功、阶段、身份/索引及世界基线序号作为一起成功或失败的状态转移，梳理学习期、战斗期、旧 host 回归和新 host 接管共用路径；针对快照先到、Resync 先到、无 Resync、不同 seq、旧 host 在途包、广播/定向、解码失败及重复包写可控内存传输测试。明确哪些消息可以缓存、哪些必须拒绝，避免目前多个扫包函数互相丢包。
2. **身份与索引**：区分稳定 SteamID、房间上行槽位、世界索引和迁移后索引；按阶段建立来源与身份的对应关系。测试稀疏参与集、加入顺序变化、断线换连接、非零索引主机迁移及旧房主回归。不能简单把原槽位改成世界索引，因为 `slot_of` 目前按原槽接上行。
3. **输入与分歧检测**：修正边沿复用，并测试一次点地、上行缺帧、重复包、恢复时输入清理；为已执行帧保留有界本地哈希缓存，测试主机哈希先到/后到、乱序、旧权威和迁移清理，不再用“无日志”代表必然一致。具体实现需先核对相位切换与内存上限。
4. **游戏规则另行复核**：继续凤凰、冰面、碰撞和 `jn` 倍率的原版证据及回归；不要把碰撞同心分离或道具平衡等待定设计选择直接作为既定复刻目标。
5. **验证与兼容**：每一批修复后将对应忽略审计测试转为正常回归，增加成功及拒绝路径，并保留三账号真机清单。模拟规则/World 格式及线上不同构建兼容性均须评估 `PROTOCOL_VERSION`；涉及状态字段时同步快照编解码与往返测试。基于当前证据还不应宣称 Steam 实机通过。
