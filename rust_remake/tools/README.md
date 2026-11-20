# tools — 098c 数据解析与交叉校验

这些脚本把 098c 存档里的原始数据（`../098c/out/*`）解析成可对照的表，
用于校验 `game-core/src/skill.rs` 的数值是否与 098c 一致。

## 1. `parse_w3a.py` — 解析 `war3map.w3a`（技能对象数据）

**重要**：本仓库里的 `war3map.w3a` **没有 `W3A!` 魔数头**，直接以 `version = 2` 开头，
且每条修改项的布局是：

```
field(4) + type(4) + level(4) + pad(4) + value + end(4)
```

- `type`：0 = int，1/2 = float，3 = cstring
- `pad`：恒为 0 的 4 字节（**不是**标准 w3a 格式，必须计入）
- `end`：恒为 0 的 4 字节

记录结构：`oldId(4) + newId(4) + nMods(4) + mods`。
脚本用「解析必须**精确**消费到下一个记录头」来验证布局（已用 S000/S012/S013 三个大记录验证通过）。

输出：`../098c/out/w3a_table.json`，形如：

```json
{"S013": {"old": "AHta", "levels": 20,
          "acdn": {"1": 16.0, ..., "11": 14.0, ...},
          "tip":  {"1": {"Cooldown": 16.0}, ...}}}
```

- A 形态 = 等级 1..10，B 形态 = 等级 11..20（098c 用 `SetUnitAbilityLevel(id, lvl+10)` 切形态）
- `acdn` 是**引擎强制**的逐级冷却（权威）；`tip` 是从 tooltip 文本里正则抽出的
  Damage / Range / Cooldown / Duration

## 2. `skill_crosscheck.py` — 与我们的定义对表

先导出我方数值：

```bash
cargo run -q -p game-core --example dump_defs > _ours.tsv
python tools/skill_crosscheck.py
```

（`_ours.tsv` 与本脚本同目录运行时即可。）

输出差异清单：`cooldown` / `damage` / `duration` / `range` 四类，逐技能逐等级。

**注意**：`SkillId::as_u32()` 返回的是 enum **判别值**（S002=39），
与数字后缀无关；`dump_defs.rs` 里维护了 `(后缀, 判别值)` 映射表。

## 3. `gen_w3a_tests.py` — 固化回归测试

把「双方已一致」的 `acdn` / Duration 值写进 `game-core/src/skill.rs` 的
`w3a_cooldown_crosscheck` / `w3a_duration_crosscheck` 两个测试，
防止后续改动悄悄偏离 098c。S007B / S011B（我方未实装 B 形态）会被跳过。

## 已知差异（有意为之）

| 项 | 说明 |
|---|---|
| S007B / S011B | 我方未实装 B 形态（098c 两形态共用同一 handler，仅引擎冷却不同） |
| S000 | 098c `alev = 24`，我方 `max_level = 10`（受研究上限约束） |
| S022 / S023 等 | 非玩家技能 / 已移除 |


## 4. `parse_objects.py` — 解析 `war3map.w3t`（物品）/ `w3b` / `w3h`

物品（`w3t`）提供：`unam`（物品名，如 `Boots 3`）、`iabi`（挂载的物品能力，如 `A007`）、
`igol`（金币价）、`utip`。**所有 `igol` 都是 0** —— 印证 `game-core/src/item.rs` 的说明：
098c 的物品价格写在 JASS 商店表（`bD`/`ED`）里，不在物体数据。

物品的**属性数值**在 `w3a` 的*物品能力*里（`A000/A004/A005/A007/A009/A00D/A00F/A00H`，字段 `Ilif` 等），
由 `parse_w3a.py` 解析；本脚本给出「物品 → 能力」映射。

### 布局坑（**与 w3a 不同**）

本存档这些文件**无** `W3T!` 等魔数头，直接以 `version` 开头：

```
version(4) + n_orig(4) + n_orig×(old(4)+new(4)) + n_custom(4) + records
记录: old(4) + new(4) + nMods(4) + mods
```

| 类型 | 布局 | 备注 |
|---|---|---|
| 数值 (type 0/1/2) | `field(4)+type(4)+level(4)+value(4)` | 16 字节，**无结束符** |
| 字符串 (type 3) | `field(4)+type(4)+cstring+4字节` | **无 level**；末尾 4 字节在 w3t 恒为 0，在 w3u 是对象 id |

对比 `w3a`（见 §1）：数值 `field+type+level+**pad**+value+**end**`、字符串 `field+type+level+cstring+end`。
**两者不能共用同一套 mod 尺寸。**

`w3t`/`w3b`/`w3h` 已通过「精确消费到文件末尾」校验（24/3/2 条记录）。

### `w3u`（单位）：头部语义不同 → 用「候选头扫描 + 精确闭合」

`w3u` 的 `version` 之后那个计数**不是**普通的 `n_orig`（按 `n_orig` 解析会立刻崩），
但记录头 `old(4)+new(4)+nMods(4)` 与 mod 尺寸与 w3t 一致。做法：

1. 扫描所有可能是记录头的偏移（`old`/`new` 可打印或全 0、`nMods` ∈ 1..400、
   紧随其后是合法字段名、再后面 `type` ∈ 0..3）；
2. 逐个解析 `nMods` 个 mod，只有**恰好闭合到另一个候选头或文件末尾**的才保留。

结果：**50/51 条精确闭合** ✅（唯一未闭合的是记录内部的假阳性头）。

**数值位置差异**：w3u 把值放在 **`+8`**（不是 w3t/w3a 的 `+12`/`+16`）：

```
field(4) + type(4) + value(4)   + trailer(4)   # 数值，16 字节
field(4) + type(4) + cstring    + trailer(4)   # 字符串
```

### w3u 交叉校验结论

| 项 | 结果 |
|---|---|
| Warlock 英雄（`hpea→h000`） | `umvs`=**210**、`uhpm`=**100** → 与 `balance.rs` 的 `base_speed`/`max_hp` **完全一致** ✅ |
| 障碍物单位（`obs0..obs6` / `obt0..obt6`） | 单位 `uhpm`=1000 但**未使用**；JASS `constant real nx=40` 才是可摧毁 HP（配 `gv[]` 计数 + "40/40" 飘字）→ 我方 40 ✅ |
| 商店/UI 单位 | `u000`(Merchant)/`u001`(Spells 1)/`u002`(Spells 2)/`u003`(Items)/`u004`(Stone of Jordan)/`u005`(Sell)，`uabi` 指向 `S024`-`S028` 等 |
| Warlock 技能槽 | `uabi = W001,W003,W007,W004,W005,W006,W002,W000`（8 个形态切换按钮） |


## 5. `dump_defs.rs` / 物品对照

- 技能：`cargo run -q -p game-core --example dump_defs > _ours.tsv`
- 物品：见 `game-core/src/item.rs` 的 `w3t_crosscheck_item_bonuses` 测试
  （锁定 `Ilif` 生命加成与速度之靴三档；w3t `unam` 实证 I007=Boots 3、I008=Boots 2）。

## 6. `gen_demo_icon_pack.py` — 生成演示图标包

生成一个覆盖全部技能 / 物品键的「演示图标包」（汉字 + 底色方块，占位风格），用于测试
本地图标包与创意工坊上传。详见 `archive/ICON_PACK_PLAN.md`。

- 依赖：**Pillow**（`pip install pillow`）+ 仓库字体 `assets/fonts/LXGWWenKaiMonoLite-Medium.ttf`。
- 键表来源：调用客户端 `cargo run -q -p client -- --dump-icon-keys`（**权威**，不在 Python 里重复维护 id/名字）。
- 用法：`python tools/gen_demo_icon_pack.py [输出目录]`（默认 `%APPDATA%/warlock_brawl/icons/DemoIconPack`）。
- 产物：`icons/skill/*.png`、`icons/item/*.png`、`circle_brawl_pack.ini`、`keys.txt`、`preview.png`。
- 回游戏「设置 → 图标包」选 `Demo Icon Pack` 即可看到；真实包同名替换 PNG 即可。

## 7. JASS 检索工具（098c 与 JASS 对齐用）

> raw `.j` 用 **`CR` 分行**（LF 仅 85 处），`findstr`/多数编辑器会数错行；下列脚本按 `[\r\n]+` 切分。
> ⚠ **行号口径**：与历史文档（旧 `Select-String`）**不可比**——引用一律以**函数名**为准。

| 脚本 | 用途 |
|---|---|
| `jass_find.py <regex> [--ctx N]` | 检索 raw `war3map.j`（按 `[\r\n]+` 切分）；`--file` 可指定其它 `.j`（如 098b）|
| `jass_where.py <行号…>` | 给出行号所属**函数**（| `--file`，`--stdin`）|
| `jass_func.py <函数名…>` | 打印整函数（`--contains` 模糊）|
| `dump_tooltips.py [S0xx…]` | 从 `098c/out/w3a_parsed.json` 抽 `anam`/`aub1`（**tooltip 原文**；⚠ tooltip≠code）|

```bash
python tools/jass_find.py "^function mI "
python tools/jass_where.py 7899 8003
python tools/jass_func.py mC qC QC
python tools/dump_tooltips.py S008 S009
```

- 供「与 JASS 对齐」核对：见 `SKILL_ALIGNMENT_LEDGER.md` §14（矩阵）/§15–§18（逐项复核）、`JASS_FIELDS_098c.md`。
- （w3q 升级价：布局特殊，已不在本目录脚本内；结论固化在 `ECONOMY_RECHECK.md` §3。）

---

## 卡死自动转储（真机/多机联机测试）

`tools/hang-watch.ps1`——看门狗：本机 `client.exe` 出现**真 hang**（窗口/线程不泵消息，或 CPU 完全冻结）时，
自动把内存转储写到仓库 `logs\hang-<时间>-pid<PID>.dmp`（+ 同名 `.txt` 上下文），
事后把 `logs/` 拷回来即有现场，不需要 procdump/WinDbg。

- 由 `run-steam.ps1` **自动拉起**（无需手动）；启动时会打印 `== hang-watch: 已启动卡死看门狗 ==`。
- 判据（实测校准）：对该进程的顶层窗口发 `SendMessageTimeout(WM_NULL/WM_GETTEXT)`，
  **至少一个窗口超时**即初步判定（排除 `ConsoleWindowClass`/`PseudoConsoleWindow`——
  它们由 conhost 代泵、健康时也永远响应）；连续 2 次成立才转储。
  辅助判据：进程 CPU 时间连续 `2×HangSeconds` 秒不变（覆盖“所有线程都被阻塞”）。
  注：`IsHungAppWindow` 实测**不可靠**（把主线程挂住 16s 仍返回 false），故不用。
- 验证方式：用 `SuspendThread` 挂住 `client.exe` 主线程模拟真 hang → 约 9s 内自动转储成功
  （0.2MB，探活日志 `first='Window Class'`）；恢复后看门狗会打印“恢复正常（撤销可疑计数）”。
- 分析：`cdb -z logs\hang-*.dmp -c "~*k"`（看所有线程栈），或把 dmp 交给人/AI。
- 多实例同机时，各 watcher 会看到同一批进程；已有转储时其余 watcher 自动跳过（不重复转储）。

---

## 联机 soak 报告（真机验收用）

真实 Steam 无图形锁步入口、600/3600 帧实测及启动/回收命令见 [STEAM_LOCKSTEP_3A1.md](STEAM_LOCKSTEP_3A1.md)。它复用正式 HostLockstep/ClientLockstep，按 seq 独立比较三端完整输入帧，并分别判定协议与自动化结果。

`tools/steam-offline-audit.ps1`——无需 Steam 登录的一键网络、核心游戏和客户端基线，以及联机、死亡竞赛和原版规则差异探针，详见 [三账号测试清单](../STEAM_THREE_ACCOUNT_TESTS.md)。`REPRODUCED` 指已知反例仍存在。零测试会记为 `ERROR`。

`tools/soak-report.ps1`——只读日志，把多台机器的 `console-*.log` 汇总到健康、迁移、配置同步和流量四张表。

- **Health**：`!IsLocked` / `interfacemap` 断言、`[steam] session ready`、`adopt`、`NO frames`、`ClientWait` 超时、`AUTO-DROP`、`DESYNC/panic`、`Phase-B STALL`；
- **Migration**：选举次数、**选举结果 != `lobby_owner`**、`I am new host`、`superseded`、`migrated`、`resumed`；
- **Traffic peaks**：`queued` / `req` / `pending` 峰值。

默认每个机器目录（`logs/`、`logs_2/`、`logs_3/`）取**最新**一份 console 日志；`-All` 取全部，`-Path 'dir/*.log'` 指定文件，`-Csv` 输出表格数据。默认最新文件不一定来自同一场，应按大厅、账号及时间先核对。`CfgEnter`、`CfgSendLines`、`CfgGot` 是日志行数，其中发送日志有采样，不能换算消息数或等待秒数；`QueuedMax` 是观测到的累计入队计数最大值，并非队列长度。`Verdict` 是按日志关键词的启发式结果；期望的主动断线也可能产生 AUTO-DROP，显示 FAIL 不等于用例失败，显示 OK 也不证明场景已覆盖或状态一致。

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools/soak-report.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File tools/soak-report.ps1 -Csv > soak.csv
```

判读：`Verdict=FAIL` 仅由 `DESYNC/panic`、`Phase-B STALL`、`AUTO-DROP`、或**选举结果与 `lobby_owner` 不一致**触发；`WARN` 为断言 >2、`NO frames`、`ClientWait` 超时或 `session ready` 多次（说明 SteamAPI 被重开）。
