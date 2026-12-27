# Circle Brawl · Steam v119 验收与上传记录

2026-12-27 构建时，分支 `codex/playtest-v107` 位于 `12a8155`，工作区还有未提交改动。两份候选的协议都是 119。2026-12-28 上传的是验收过的 **RC02**，上传前没有重新编译。以下 `target/` 链接指向控制机本机证据，不随 Git 分发。

## v119 发布对应关系

| 版本 | AppID / Depot | Steam BuildID | Depot ManifestID |
| --- | --- | --- | --- |
| [正式版](https://partner.steamgames.com/apps/builds/908660) | 908660 / 908661 | `27718367` | `6984285141924581861` |
| [Demo](https://partner.steamgames.com/apps/builds/1042120) | 1042120 / 1042121 | `27718370` | `4738894893342240845` |

Git 标签 `v119` 标识这两份构建对应的源码。两份 [SteamPipe 上传回执](../../target/steam-rc-v119-02-upload/verified-uploads.json) 均已核验。两个 Depot 相对各自的 v115 都只有 `client.exe` 发生变化。正式版有两个数据块由 SteamCMD 补传成功。默认分支由发行者在 Steamworks 手动切换，此处只记录上传结果。

受验源码归档 [sources.zip](../../target/steam-rc-v119-02-evidence/sources.zip) 的 SHA-256 为 `B8CADFDBE35256872C460C9BF9C9C0E42F964D8DE4DE7E9CF0E91B49ACA8F44E`。比对 Git 中的文本时应考虑行尾规范化。上传包以表中 BuildID 和下方 EXE 哈希为准。

## 本次玩家可见范围

* 默认 Steam 个人混战使用[统一开局](../../client/src/main.rs#L10056)和[同一条时间线](../../client/src/steam/timeline.rs#L82)。房主确定名单和配置后，从第 0 帧同步商店、过渡、战斗和回合切换。未满房人数或规则变化导致旧确认失效，见[房间实测](STEAM_MENU_EXIT_AUDIT.md#L121)。其他游戏模式、分队仍使用原有商店和对局流程。保留无需加赛的平局规则。
* [协议版本](../../game-core/src/lib.rs#L177)与 v115、v118、v10119 隔离。[刷新列表](../../client/src/main.rs#L10719)只保留同版本房间，[加入后](../../client/src/main.rs#L11023)还会检查版本。[旧版归队记录](../../client/src/rejoin.rs#L257)及[有正确校验和的异版快照](../../client/src/steam/timeline/opening/gui/returning.rs#L134)有离线回归。未将这些检查计作真实 Steam 邀请测试。
* [启动脚本](../../run-steam.ps1#L19)、[打包脚本](../../publish.ps1#L62)和[提交前检查](../../check.ps1#L34)统一选择 `client/unified-ffa`，Demo 额外带 `client/demo`。单独选 `client/steam` 仍编译旧流程。双版本继续使用各自的 AppID。[EXE 自检](../../client/src/main.rs#L14777)在创建窗口和初始化 Steam 之前返回。打包时校验 GUI 子系统、版本、AppID、功能开关和随包文件。每个 `manifest.json` 保留在 `content` 外。

## 构建与离线结果

| 本地候选 02 | AppID / Depot | client.exe SHA-256 |
| --- | --- | --- |
| [正式版](../../target/steam-rc-v119-02-full/manifest.json) | 908660 / 908661 | `2DBFB0413DAF5BCA574008A824F80FF1E4532CBAAA6694F7D94BF27111C3DD34` |
| [Demo](../../target/steam-rc-v119-02-demo/manifest.json) | 1042120 / 1042121 | `F43F147FA82E7B9EA644EBAEA850F4813A4FEAE553F1CE3EC0D41EF15145E745` |

两份候选均用 Windows PowerShell 的 `publish.ps1 -BuildOnly -Target full|demo -CandidateName <新目录名>` 生成，目录名以 `steam-rc-` 开头。同一目录不重复使用。[构建复核](../../target/steam-rc-v119-02-evidence/build-audit.json)包含四项随包文件的哈希。两版只有 EXE 不同。工作区含 [99 份归档输入](../../target/steam-rc-v119-02-evidence/sources.sha256)，含四个 crate 的 src、清单、锁文件和两个打包/启动脚本。仅凭 HEAD 无法重建本次候选。

* [候选 01](../../target/steam-rc-v119-01-evidence/build-audit.json)的两轮三机测试分别为[两小局 98/98](../../target/steam-rc-v119-01-evidence/rounds/test-v119-whole-chat-abc-20261227T073255-86ec973-1/report.json)和[换主归队 70/70](../../target/steam-rc-v119-01-evidence/handoff/test-v119-seed-return-20261227T073700-a831386-1/report.json)。[提交前检查](../../target/steam-rc-v119-01-evidence/precommit.log)在统一帧 Clippy 失败。保留该包和失败记录。
* [候选 02 相对 01 的 Rust 差异](../../target/steam-rc-v119-02-evidence/changes.patch)只有两处。为本机购物结果定义类型别名，成功接任房主时用 Box 临时转移 HostLockstep，随后交给原有持有者。未更改选主、购物结算或帧格式。
* [候选 02 工作区](../../target/steam-rc-v119-02-evidence/full-test.log)启用 `client/unified-ffa,client/gui`，1027 通过、0 失败、39 忽略。[提交前检查](../../target/steam-rc-v119-02-evidence/precommit.log)默认工作区、正式版、Demo 各自的编译、测试、严格 Clippy 共 9 步通过。Demo 客户端 357 通过、0 失败、3 忽略。重复运行的用例不累计。忽略用例中包括历史审计模型和需单独显式启动的 Steam 测试。

## 候选 02 正式版三机实测

PC-A 开房，B/C 参与，使用 908660 的正式版候选，均为真实 Steam GUI 进程。控制脚本给指定窗口投递输入，三端各用独立的用户数据目录，关闭声音。汇总见[本机验收清单](../../target/steam-rc-v119-02-evidence/verification.json)。三轮共观察到 10 个进程正常退出，含 B 归队前的第一次退出。没有复现旧构建的退出码 1。

| 场景 | 三端实测及复核结果 |
| --- | --- |
| [购物、两小局、全程聊天、返回菜单](../../target/steam-rc-v119-02-evidence/rounds/test-v119-whole-chat-abc-20261227T074628-cc70310-1/report.json) | 98/98 项。A/B/C 各 5,764 帧，逐帧输入和 World 哈希一致。B/C 各 196 次在线对照全部吻合。三端分别收到 10 条测试消息，覆盖房间、购物、过渡、战斗、暂停和结算。B/C 各有 7 条随局聊天记录，A 关闭了聊天记录。|
| [换主、归队与暂停](../../target/steam-rc-v119-02-evidence/handoff/test-v119-seed-return-20261227T074242-579478c-1/report.json) | 70/70 项。B 关窗重开，A 主动退出对局，C 在下一帧号 2157 接任。A、B 分别从 2172、2427 归队。A/B/C 各记录 6,189 / 5,668 / 6,204 帧。共同的 5,668 帧无差异，各自[实际应用的帧均有记录](../../target/steam-rc-v119-02-evidence/handoff/test-v119-seed-return-20261227T074242-579478c-1-coverage.json)。[四个恢复位置](../../target/steam-rc-v119-02-evidence/handoff/test-v119-seed-return-20261227T074242-579478c-1-seed.json)与对应的上一帧 World 哈希一致。没有模拟断网。|
| [带战斗操作的两小局](../../target/steam-rc-v119-02-evidence/battle/test-v119-battle-abc-20261227T122830-77227a1-1/report.json) | 初版报告 101/110，保留 FAIL。三端各 5,471 帧，输入和 World 哈希无差异。B/C 各 186 次在线对照全部吻合。三份 CBR 字节相同，候选程序回放均通过。9 项命令序列检查的独立复核见下文。|

### 战斗输入的实际效果

初版脚本把技能名的数字部分当成了线上编码，并要求六个动作各只出现一帧。[正式编码](../../game-core/src/netcode.rs#L134)调用 `SkillId::as_u32`，[火球 S000 是 36](../../game-core/src/skill.rs#L446)，[天罚 S001 是 55](../../game-core/src/skill.rs#L465)。[普通施法会持续采样到权威帧确认](../../client/src/main.rs#L3315)，[S 按住生效](../../client/src/main.rs#L12073)，[右键边沿与持续移动目标分开处理](../../game-core/src/world.rs#L1011)。初版按三个录像各检查三个槽位，同一错误预期产生了 9 项失败。

沿用原始报告和录像。另从[候选源码快照](../../target/steam-rc-v119-02-evidence/sources.zip)取出时间线、初始建局与结算函数，链接打包时的 net 和 game-core，在本机离线[重放 C 录像](../../target/steam-rc-v119-02-evidence/trace.py)。按实机记录逐帧比对 [5,471 个 World 哈希](../../target/steam-rc-v119-02-evidence/battle.trace.log)，全部一致。[效果复核](../../target/steam-rc-v119-02-evidence/verify-effects.py)通过正式 Action 解码，检查所有战斗输入、实际施法状态、冷却、位移和火球对象。下表使用[重放结果](../../target/steam-rc-v119-02-evidence/effects.json)，数字都是权威帧号。

| 玩家 / 槽位 | 首次天罚 → S 取消 | 第二次天罚 → 改放火球 | 右键新指令 | 最后天罚 → 生效 |
| --- | --- | --- | --- | --- |
| A / 0 | 4337 → 4345 | 4434 → 4452 | 4531 | 4789 → 4831 |
| B / 2 | 4411 → 4417 | 4506 → 4524 | 4604 | 4862 → 4904 |
| C / 1 | 4339 → 4347 | 4434 → 4452 | 4530 | 4787 → 4829 |

三人前两次天罚均未进入冷却，各发出一颗火球。每人只有一次右键边沿，随后发生位移，最后一次天罚各结算一次。第二小局终局为 5470，C 得 2 分。该轮没有测右键取消天罚。三端在返回菜单后各记录一次 `PostConnectionStateMsg` 断言，未观察到退出失败。保留[原始 stderr](../../target/steam-rc-v119-02-evidence/battle/test-v119-battle-abc-20261227T122830-77227a1-1/A/stderr.log)，不对原因作推断。

仓库的三个 Steam 报告器测试文件另有 55 项离线用例通过。这些用例没有覆盖上述本地临时脚本的错误假设。今后复用此场景，应按正式解码后的动作边沿和施法状态验收。

## 候选 02 发布前补测

2026-12-27 晚，按原哈希从两份候选的 content 复制到独立目录。三个场景各执行一次，控制机通过 SSH 驱动真实游戏窗口，使用独立的本地用户数据目录及 `--no-audio`。三组共 10 个进程，含 2 个 v115 进程。真实退出码都是 0，无看门狗超时和 `PostConnectionStateMsg` 记录。[结果与程序身份](../../target/steam-rc-v119-02-additional/summary.json) · [129 项文件校验](../../target/steam-rc-v119-02-additional/SHA256SUMS)。本节单独记录，未改写此前的报告。

| 场景 | 证据及范围 |
| --- | --- |
| [PC-A Demo 1042120](../../target/steam-rc-v119-02-additional/demo/test-v119-demo-local-20261227T130043-1a2f4fa-1/report.json) | 14/14 项。Steam 会话就绪，打开本机设置并返回，训练场调整为 4 个移动施法陪练。按回车进入，空格开始，退出到菜单后用空格再次进入，陪练数量与类型保留。第二次也正常返回并打开设置。记录了 F、S、F、G、F 按键，未逐项断言技能效果。未测试 Demo 多人房。 |
| [正式版三机最后生还](../../target/steam-rc-v119-02-additional/lms/test-v119-last-survivor-abc-20261227T130206-c23cf94-1/report.json) | 57/57 项。A 开房，首轮购物 18 秒。C 买 1 双速度之靴，三端一致记录槽 1 有鞋、余 15 金，另两槽各 20 金。三端均收到战斗按键，结算于 seq 1492，世界哈希 `b4fa4ecacab175d1`，剩余存活者 C，按槽位计分 0、1、0，名次 C、B、A。三端正常回菜单。[原流程的录像入口](../../client/src/steam.rs#L1055)限定个人混战。本次核对开局、购物和结算，未验证最后生还的逐帧录像。 |
| [v115 和 v119 混用](../../target/steam-rc-v119-02-additional/compat/test-v119-v115-rooms-20261227T130610-f845d1e/report.json) | A 创建 v119 房，B 使用对照过旧版清单的 v115 创建房间。C 的 v119 列表只显示 A。分别用 `+connect_lobby` 和两间真实房号模拟冷启动邀请。新进旧、旧进新都在 Steam 返回 LobbyEnter 后由游戏拒绝，未进入准备或对局。同版 v119 加入成功，C 收到规则，A 记录一名客户端。未发送好友邀请，未操作 Steam 叠加层。 |

本节补测没有覆盖实际断网、旧版安装直接升级时的归队按钮、旧局中途更新，也没有覆盖所有非默认模式。保留原有离线的跨版本归队拒绝和三机同版换主归队结果。验证补测可在 rust_remake 执行 `python -B target/steam-rc-v119-02-additional/finalize.py`。

## 受验包的使用边界

本机 [seal.py](../../target/steam-rc-v119-02-evidence/seal.py) 已核对 99 项工作区输入和 [272 项文件校验](../../target/steam-rc-v119-02-evidence/SHA256SUMS)，后者相对 `target/`。在保留原始文件的控制机上，从 rust_remake 执行 `python -B target/steam-rc-v119-02-evidence/seal.py` 可只读复核三份报告、原始日志、源码快照和双版本文件。该脚本的本地验收记录停留在上传前，上传凭据见页首回执。

[正式版 VDF](../../target/steam-rc-v119-02-evidence/app_build_908660.vdf) 和 [Demo VDF](../../target/steam-rc-v119-02-evidence/app_build_1042120.vdf) 直接引用受验候选的 content 目录，均未设置 SetLive。现有 publish.ps1 常规上传入口会重新编译。复用候选时应检查 content 中只有清单内的四个文件，并复制到独立目录运行，避免新增日志被打包。按 `6cea0ed` 的分发约定，开发用音效不随包分发。

## 正式版手测与限制

* [PC-A 录像复算](../../target/steam-rc-v119-02-hands-on/smite/audit.log)覆盖 6,395 帧。三名角色半径均为 30，4 次生效的天罚半径均为 250。另有 14 组离线边界检查通过。这是玩家退出前的录像片段。
* [输入法手测](../../target/steam-rc-v119-02-hands-on/test-v119-manual-play-20261227T133346-a075ff1-1/ime-check.json)中，玩家反馈正常。PC-A 记录了 8 次组字和提交，房间、商店、战斗分别为 2、2、4 次。三端收件的发送者、长度与回合顺序一致，未比对聊天正文。三端退出码均为 0。
* 未验收 Demo 多人对局、所有输入法组合及音频包播放。此前[旧构建的关窗异常](STEAM_MENU_EXIT_AUDIT.md)仍未定位。

## Steam 更新公告

**标题**　Circle Brawl v119｜个人混战从购物开始同步，聊天贯穿整场对局

**摘要**　购物结束后有约 3 秒检查配装。换主后可按新房主的进度继续，最高分并列不再加赛。按 Shift+Enter 随时聊天，非房主也能录制个人混战。

[公告正文（Steam BBCode）](../STEAM_UPDATE_v119_zh-CN.bbcode.txt) 包含新旧版本房间、归队与录像的兼容性提醒。
