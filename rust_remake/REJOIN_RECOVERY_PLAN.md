# 归队恢复状态机规划（REJOIN_RECOVERY_PLAN）

> 状态：**规划与审计记录，尚未改代码**。
> 日期：2026-12-11。
> 分支：`codex/playtest-v107`（最后两个归队提交尚未合入 `master`）。
> 目的：把近期“归队恰好发生在商店/配置过渡窗口”的点状修复，收口为可测试的恢复基线状态机。

---

## 0. 一句话结论

归队类问题中，**“恢复时机 / 基线选择”这一类可以在归队入口统一解决**：host 只在权威状态稳定时提供恢复基线，过渡期间只登记“待归队”，不发送旧快照，也不让心跳改变校验/在线状态。

但“本地商店配置合并、槽位映射、输入/施法状态清理、Steam owner 授权”仍有各自独立的根因，不能全部塞进 `ReconnectReq` 分支。

---

## 1. 最后一次接手工作

最后两个提交：

- `731c8d3 fix(steam): commit a fresh recovery snapshot after shop verification`
- `014f095 fix(steam): defer rejoin until shop verification commits`

### 1.1 已做的处理

1. `HostLockstep::commit_combat_snapshot()`（`net/src/lockstep.rs:330`）
   - 校验通过后，用当前 `next_seq` 提交一份新的战斗快照。
   - 不再复用学习期/商店期的旧快照。
   - 同时切换 `recovery_uses_world_slots`，并清空 `reconnect_cooldown`。

2. `HostVerify` 期间延迟归队（`net/src/lockstep.rs:1334`）
   - 当 `config_proof.is_some()` 时，`ReconnectReq`：
     - 只记录端点；
     - 若该端尚未掉线，则标记掉线，避免它阻塞商店校验；
     - **不发快照、不发 Resync**，只回暂停状态。
   - 校验提交后，下一次 `ReconnectReq` 才收到战斗快照。

3. 校验期间心跳不能解除等待（`net/src/lockstep.rs:1257`）
   - `dropped[c] && config_proof.is_some()` 时，`RoomState` 只更新地址，不解除掉线。

4. 新回归
   - `reconnect_during_shop_verification_waits_for_commit_without_blocking_it`
   - `reconnect_at_shop_commit_uses_combat_snapshot_at_the_same_sequence`

### 1.2 离开前的三机实测证据

最后两个提交前，原接手工作已经留下三组三机 Steam GUI 实测（均在 `target/`）：

| 证据 | 场景 | 结果 |
|---|---|---|
| `target/gui-v116-shop-verify-live/.../report.json` | `HostVerify` 期间重启归队 | **FAIL**：归队快照为 `phase=Learning`、`seq=0`，仍是旧商店状态 |
| `target/gui-v116-shop-commit-live/.../report.json` | 商店提交附近归队 | PASS：恢复为 `Fighting`、槽 2、15 金、`Boots1`；终局一致，三端退出 0 |
| `target/gui-v116-shop-verify-fix-live/.../report.json` | 加诊断 gate 后 `HostVerify` 期间归队 | PASS：归队被延迟，提交后恢复 `Fighting`、`seq=2`、槽 2、15 金、`Boots1`；首共享帧 seq=60 三端哈希一致，终局一致，三端退出 0 |

修复后那轮使用 `diagnostic-only.patch` 人工保持第一帧未提交，以扩大验证窗口；它不是正式构建。

另有 `target/v116-shop-rejoin-audit/` 两个独立探针：

- `result.txt`：同一 seq 下，提交前快照恢复为 `Learning/20 金/无靴`，提交后恢复为 `Fighting/15 金/有靴`。
- `verify-rejoin-clock.txt`：
  - 60 updates/s：客户端预算 15.00s，host 在 12s 提交，12.02s 接受快照；
  - 120 updates/s：预算 7.50s，12s 前客户端已过期；
  - 144 updates/s：预算 6.25s，同样过期。

这证实了一个**尚未修复的真实边界**：`REJOIN_TIMEOUT_TICKS = 900` 按 update 次数计数，而不是墙钟；高刷新率下等待商店提交会提前超时。

### 1.3 当前判断

方向正确，但仍是**点修**：判断条件只覆盖 `HostVerify`，没有覆盖更早的 `HostGather`，也没有把“待归队”和“已掉线/已离开”真正分开。

---

## 2. 当前机制与关键窗口

### 2.1 host 商店阶段

| 阶段 | 代码位置 | `config_proof` | 当前快照 | 归队现状 |
|---|---|---|---|---|
| 正常学习期 | `client/src/main.rs:5651` 附近 | `None` | 每帧/周期更新的学习快照 | 正常归队，可继续购物 |
| `HostGather`：商店截止后收最终配置 | `client/src/main.rs:8264` | `None` | 仍是最后一份学习快照 | **当前新修复未覆盖** |
| `HostVerify`：广播全量配置并等摘要校验 | `client/src/main.rs:8371` | `Some` | 旧快照仍在，但新代码拒绝发送 | 等待，提交后恢复 |
| 提交战斗基线 | `client/src/main.rs:8391` | 清空 | 新的战斗快照 | 可正常恢复 |
| 战斗期 | `client/src/main.rs:8406` | `None` | 周期快照/按需实时快照 | 正常归队 |

### 2.2 尚存的结构性问题

#### A. `HostGather` 未纳入恢复 gate

`HostGather` 阶段 `config_proof == None`，因此：

- `ReconnectReq` 仍会解掉该端并返回旧学习快照；
- 客户端安装快照后 `install_rejoined_world()` 把 `net_cfg` 置回 `Idle`（`client/src/steam.rs:685`）；
- 它之后走学习期心跳/增量 `PlayerCfg`，不一定发送 `PlayerCfgFinal`；
- host 的 `all_final_cfgs()` 可能一直不满足，直到 `STEAM_SHOP_HOST_STAGE_TIMEOUT_SECS = 15s` 超时；
- 客户端 `REJOIN_TIMEOUT_TICKS = 900`（约 15s），极端情况下可能先超时回菜单。

结论：**需要在 HostGather 进入/退出时显式设置恢复 gate，而不是只看 `config_proof`。**

#### B. `dropped` 状态被兼职使用

当前用 `mark_dropped()` 表示“不要阻塞商店校验”，但它同时可能影响：

- 在线集合 / “已离开” UI；
- 默认输入占位；
- 结算、迁移和后续资格判断。

“正在等待恢复基线”不等同于“已离开”。长期应拆为：

```text
online / dropped / rejoin_pending
```

短期可以先用独立布尔集合 `rejoin_pending[c]`，避免扩大 `dropped` 语义。

#### C. 客户端归队超时没有区分“host 正在过渡”

延迟归队最多可能经历：

```text
HostGather 最长 15s + 3s 过渡 + 网络延迟
```

而客户端归队超时约为 15s。需要产品/协议决定：

- 由 host 回一个明确的“正在等待商店提交”状态，客户端延长/重置超时；或
- 保持静默等待，但把归队超时上限调到覆盖最坏过渡时间；或
- 超过阈值按失败回菜单，但必须避免把“正常过渡”误判为失败。

#### D. 基线缺少显式代际（epoch）

现在依赖“host 不发送旧快照”和 `seq >= previous`。这已经能覆盖大多数情况，但如果后续出现：

- 旧定向包延迟到达；
- 同一 seq 先后存在学习/战斗两份快照；
- 迁移后新旧 host 的恢复包交叉；

显式 `baseline_epoch` / `commit_id` 会更稳。

---

## 3. 目标设计

### 3.1 Host 恢复状态

建议在 `HostLockstep` 中增加显式状态：

```text
RecoveryStable
RecoveryTransitioning { reason: ShopGather | ShopVerify | RoundBoundary | ... }
```

或最小版本：

```text
recovery_ready: bool
baseline_epoch: u64
pending_rejoins: BTreeSet<slot>
```

只有 `recovery_ready == true` 才允许对 `ReconnectReq` 返回 `Snapshot + Resync`。

### 3.2 归队请求的语义

`ReconnectReq` 在任何阶段都执行：

1. 校验发送者身份/槽位；
2. 更新地址与存活信息；
3. 若 `recovery_ready == false`：
   - 加入 `pending_rejoins`；
   - 返回 `PauseState`，可选返回“等待商店提交”的明确状态；
   - 不修改 `verified_cfgs`，也不把“已离开”当作最终语义；
4. 若 `recovery_ready == true`：
   - 按原流程发送定向快照 + 匹配 `Resync`；
   - 恢复上行槽 / World 槽映射。

### 3.3 稳定点提交

在以下位置调用统一的 `commit_recovery_baseline()`：

- 商店校验完成、准备进入战斗；
- 回合边界完成；
- 暂停/终局冻结帧；
- 迁移接管完成；
- 其他“World/Meta/名单/槽位同一时刻一致”的点。

提交内容应为一个原子快照：

```text
World bytes
Meta（phase / round / learn_remaining / profiles）
参与名单与槽位映射
seq
baseline_epoch
```

提交后：

1. `recovery_ready = true`；
2. `baseline_epoch += 1`；
3. 清空重连冷却；
4. 对 `pending_rejoins` 统一发送新基线；
5. 清空 `pending_rejoins`。

### 3.4 Client 接收规则

客户端只接受：

- 来自当前 host 的 **定向** `Snapshot` / `SplitSlotSnapshot`；
- 与之配套、baseline 相同的 `Resync`；
- `seq >= expect_seq`；
- 若引入 epoch：`snapshot.epoch >= 已见 epoch`，旧 epoch 一律丢弃；
- 安装后恢复本端 World 槽位和上行槽位。

---

## 4. 不在本计划内、但相关的事项

以下仍需各自处理，不应混入归队 gate：

1. 本地学习期购买保留/合并（`preserve_local_learning_config` / `preserve_local_shop_config`）。
2. 上行槽 vs World 槽拆分（已部分完成）。
3. 归队后的本地输入、施法前摇、回溯目标清理。
4. Steam lobby owner 与接管授权。
5. 归队历史选择、协议版本筛选。
6. 商店 UI 截止后的购买禁止。

---

## 5. 分阶段推进

### Phase 0：补失败回归，不改行为

先写测试，确认问题存在：

1. `HostGather` 期间归队：
   - host 未发 `PlayerCfgAll`；
   - 客户端发送 `ReconnectReq` + `RoomState`；
   - 断言 host 不应返回旧学习快照；
   - 断言心跳不应重复解除等待。
2. `HostGather` 期间归队客户端不应被要求为最终配置阻塞 host。
3. 延迟到达的旧快照不应覆盖提交后的战斗快照。
4. 归队等待超过过渡时间时，客户端行为符合产品决定。

验收：新测试在旧代码上至少有一项失败，且失败原因与上面的窗口一致。

### Phase 1：最小 host gate（已实施）

不引入大协议变更：

1. 在 `client/src/main.rs` 进入 `HostGather` 时调用 `host.begin_shop_transition()`。
2. `HostVerify` 由现有 `config_proof` 覆盖。
3. 提交战斗快照时 `commit_combat_snapshot()` 清除 `shop_transition`。
4. `ReconnectReq` / `RoomState` 改用 `recovery_deferred()`（`shop_transition || config_proof.is_some()`）。
5. 归队等待仍暂用 `dropped`，但条件已集中到 `recovery_deferred()`。

已补回归 `reconnect_during_shop_gather_waits_for_commit_without_blocking_it`。

验收：
- Phase 0 测试通过；
- 现有 net/client Steam 测试全绿；
- `cargo clippy --workspace -- -D warnings` 通过。

### Phase 2：拆出 `rejoin_pending`（已实施，保守版）

已实现：

1. `HostLockstep` 增加 `rejoin_pending[c]`。
2. 过渡期归队不再 `mark_dropped`，因此不清空输入、不清空端点、不进入“已离开”状态。
3. 商店屏障、配置收集、输入占位、空闲掉线、在线集合和接管就绪度均把 `rejoin_pending` 视为“非当前参与者”。
4. 稳定后收到 `ReconnectReq` 会清除 pending、恢复 peer，并重新进入在线集合。
5. 新增 `is_rejoin_pending()` 供测试和诊断；新增回归断言 pending 期间端点保留、在线集合排除、稳定后重新加入。

当前仍保持的保守选择：

- pending 仍不出现在 `online_ids`，避免被选为主机或参与迁移。
- UI 是否要把 pending 显示为“重连中”而不是“已离开”，仍待产品决定。

验收：
- 归队等待不再污染 `dropped`；
- 第一轮 `HostGather` 三机实测在 pending 重构后仍通过。

### Phase 2b：归队握手期间 host 丢失

已实现：

- 学习期/战斗期归队握手现在每 tick 先 pump 一次 host 包并更新存活时间。
- 若旧 host 在归队握手期间静默或主动离开，客户端不再等满 25s 回菜单，而是转入 `steam_migrating`，交给现有迁移/接管状态机。
- 新回归由三机场景覆盖：旧 host 在 B 延迟归队时被终止，C 接管，B 迁移到 C 并恢复。

### Phase 3：epoch / 明确等待状态（按需）

只有在 Phase 1/2 仍无法稳定处理延迟包或超时误判时才做：

1. 给 `Snapshot` / `Resync` / `ReconnectReq` 增加 baseline epoch；
2. 或增加 host → client 的“等待商店提交”状态包；
3. 若修改包格式，按项目规则提升 `PROTOCOL_VERSION`，并补混合构建/房间兼容测试。

### Phase 4：真机验收

至少覆盖：

1. 三机正常商店，无归队。
2. 第一轮商店 `HostGather` 中，一名玩家重启并归队。
3. `HostVerify` 中归队。
4. 校验完成后、战斗首帧前归队。
5. 局间商店（第二轮）重复上述场景。
6. 归队同时叠加暂停。
7. 归队同时叠加 host 迁移。
8. 归队后真实输入进入正确 World 槽位，并确认 World 哈希/比分/名次一致。

---

## 6. 不变量

实现和测试必须始终满足：

1. **旧基线不发送**：`recovery_ready == false` 时不得发送快照。
2. **心跳不改变过渡 gate**：过渡期 `RoomState` 不能把等待者当成已完成校验/已恢复。
3. **快照原子性**：World、Meta、phase、名单、槽位映射、seq 必须来自同一提交点。
4. **客户端只安装定向且配对 Resync 的快照**：广播快照不能用于归队纠正槽位。
5. **归队不阻塞商店提交**：host 不能因等待归队者而无法完成当前商店。
6. **归队不产生双基线**：同一 seq 不得让客户端在旧/新快照间反复切换。
7. **恢复后输入进入正确槽位**：上行槽与 World 槽分离时仍成立。

---

## 7. 待决定的问题

1. 商店截止后归队的玩家：
   - A. 本轮不再购物，等战斗基线直接进入；
   - B. 重新进入商店并参与本轮购买；
   - C. 本轮旁观，下轮恢复。
   当前实现接近 A，需确认产品意图。
2. 过渡期归队在 UI 上显示“等待商店提交”还是“已离开”？
3. 客户端归队超时是否应覆盖 `HostGather` 最坏 15s + 3s？
   - **已处理**：改为墙钟预算 `STEAM_REJOIN_TIMEOUT_SECS = 25.0`，不再使用 `900` update 计数。
   - 仍需在真实 120/144 Hz 客户端上复测；离线只能证明预算公式，不证明窗口实际刷新率。
4. `rejoin_pending` 是否参与结算/迁移资格？
5. 是否现在就引入 epoch，还是先靠 gate + 测试观察。

---

## 8. 验证记录

### 2026-12-11

- `cargo test -p net`
  - **136 passed, 11 ignored, 0 failed**
  - 包含两个新的商店归队回归。
- `cargo test -p client --features client/steam,client/gui`
  - **206 passed, 2 ignored, 0 failed**

说明：

- 首次运行 client 测试时，`target/debug` 中残留了从 `target/git-release-v109/...` 拷贝构建的旧 `game-core`/`net` 产物，导致“找不到新方法”的编译错误。
- 执行 `cargo clean -p game-core -p net` 后重新构建通过。
- 这是构建缓存问题，不是当前代码失败。
- **未运行**：完整 `check.ps1`、clippy `-D warnings`、三机 Steam GUI 实测。

### 2026-12-11 补充

- 执行完整 `check.ps1`：build / workspace test / clippy / Steam+GUI build / Steam+GUI test / Steam+GUI clippy 全通过。
- 文档提交：`0cfc500 docs(rejoin): record recovery-state plan and last rejoin work`。
- 已确认三机通道可用：`ssh PC-B`、`ssh PC-C` 均可在交互桌面会话中启动测试 Worker；PC-A 为本机。
- 已有可复用的 GUI 三机控制器位于 `target/gui-v116-shop-*-live/run.py`、`return-node.ps1` 和 `package/`，可以作为后续 HostGather 场景的基础。
- 实施 `HostGather` gate 后，用诊断构建跑通新的三机场景：
  - 第一轮：`target/gui-v120-shop-gather-live/steam-v116-shop-gather-20261211T145037-7dd42e1-1/report.json`
    - PC-B 在 `HostGather` 期间重启归队，提交后恢复为 `Fighting`、`seq=8`、槽 2、15 金、`Boots1`。
    - 首共享帧 seq=60 三端 World 哈希一致：`96fe9bbe433cc0db`。
    - 终局 seq=1445 三端哈希一致：`2e8f9b3d9c2bbb0d`，比分与名次一致。
    - **gameplay PASS**；A 进程赛后退出 1，B/C 退出 0。
  - 复测（包含墙钟超时修复的最新构建）：`target/gui-v120-shop-gather-live/steam-v116-shop-gather-20261211T150921-f34cbb9-1/report.json`
    - PC-B 恢复为 `Fighting`、`seq=19`、槽 2、15 金、`Boots1`。
    - 首共享帧 seq=60 三端哈希一致：`96fe9bbe433cc0db`。
    - 终局 seq=1305 三端哈希一致：`067ecabc0c34e306`，比分与名次一致。
    - **gameplay PASS，三端退出码均为 0**。
  - 结论：`HostGather` 延迟归队在最新构建上可重复通过；首轮 A 退出 1 未在复测重现，暂归类为间歇性赛后接管收尾。
- 第二轮商店同场景通过：`target/gui-v120-shop-gather-round2-live/steam-v116-shop-gather-round2-20261211T151303-a1e5f56-1/report.json`
  - 第一轮 B 在 `HostGather` 归队：`Fighting`、`seq=22`、槽 2、15 金、`Boots1`；第一轮结束 seq=1227，三端一致。
  - 第二轮商店截止后再次保持 `HostGather`，B 再次离开并归队：提交后恢复 `Fighting`、`seq=1240`、槽 2、25 金、`Boots1`。
  - 第二轮首共享帧 seq=1260 三端哈希一致：`78eaf836d97bbe59`。
  - 终局 seq=2270 三端哈希一致：`935cc6b2bd0bda42`，比分与名次一致。
  - **gameplay PASS，三端退出码均为 0**。
- 暂停叠加通过：`target/gui-v120-shop-gather-pause-live/steam-v116-shop-gather-pause-20261211T152028-9a0cf21-1/report.json`
  - 第一轮 `HostGather` 保持期间，host 主动暂停；B 在暂停中离开并归队。
  - 归队请求被延迟；打开提交 gate 后 host 仍保持暂停，未提前提交。
  - 恢复后 B 安装提交基线：`Fighting`、`seq=9`、槽 2、15 金、`Boots1`。
  - 首共享帧 seq=60 三端哈希一致：`96fe9bbe433cc0db`；终局 seq=1276 三端哈希一致：`74f56403a398ef08`。
  - **gameplay PASS，三端退出码均为 0**。
- 归队 + host 死亡/迁移通过：`target/gui-v120-shop-rejoin-hostdeath-live/steam-v116-shop-rejoin-hostdeath-20261211T153542-e208fc9-1/report.json`
  - A 在 B 延迟归队时被终止；C 成为新 host。
  - B 日志出现 `host lost during handshake -> migration`，随后迁移到 C 并恢复（`seq=0`、`Learning`、槽 2、15 金、`Boots1`）。
  - 解除接管系统暂停后，B/C 同步进入战斗；首共享帧 seq=0 哈希一致 `8ce1c88599f5dd44`。
  - 终局 seq=1210 哈希一致 `a3cc481210bb7eb7`，比分/名次一致；A 注入退出 `-1`，B/C 为 0。
  - `rejoin_pending` 重构后的最新构建复测再次通过：`target/gui-v120-shop-rejoin-hostdeath-live/steam-v116-shop-rejoin-hostdeath-20261211T154602-bb677f1-1/report.json`（终局 seq=1245，哈希 `f82114e7be3f4b19`，A `-1`，B/C 0）。
  - 墙钟 host 静默修复后的复测也通过：`target/gui-v120-shop-rejoin-hostdeath-live/steam-v116-shop-rejoin-hostdeath-20261211T161338-1d73387-1/report.json`（终局 seq=1182，哈希 `66ce2beb515806a0`，A `-1`，B/C 0）。
- `rejoin_pending` 重构后第一轮 `HostGather` 三机复测通过：`target/gui-v120-shop-gather-live/steam-v116-shop-gather-20261211T154150-d0a6836-1/report.json`
  - B 恢复 `Fighting`、`seq=6`、槽 2、15 金、`Boots1`；首共享帧 seq=60 哈希 `96fe9bbe433cc0db`；终局 seq=1305；三端退出 0。
- 双客户端同时归队通过：`target/gui-v120-shop-gather-double-rejoin-live/steam-v116-shop-gather-double-rejoin-20261211T162811-603cd81-1/report.json`
  - B/C 在 `HostGather` 期间同时离开并重启归队；host 不提前发快照，store 屏障在两者 pending 时仍能提交。
  - B 恢复 `Fighting`、`seq=1`、槽 2、15 金、`Boots1`；C 恢复 `Fighting`、`seq=44`、槽 1、20 金、空背包。两者快照 seq 不同是正常的，因为 host 在两次请求之间已推进。
  - 首个三端共有的 round-1 帧 seq=60，哈希一致 `96fe9bbe433cc0db`。
  - 终局 seq=1305 哈希一致 `1270182d2682946e`，比分/名次一致；三端退出 0。
- 第二轮商店 + 双客户端归队通过：`target/gui-v120-shop-gather-round2-double-live/steam-v116-shop-gather-round2-20261211T163521-b0e5835-1/report.json`
  - 第一轮商店 B 单客户端归队正常，第一轮终局 seq=1244 三端一致。
  - 第二轮 `HostGather` 中 B/C 同时离开并归队，两者都进入 pending；host 正常提交。
  - B 在第二轮恢复：`Fighting`、`seq=1255`、槽 2、25 金、`Boots1`；C 恢复：`Fighting`、`seq=1273`、槽 1、30 金、空背包。
  - 首共享 round-2 帧 seq=1320，哈希一致 `3ead8a6c05c24372`；终局 seq=2321，哈希 `b075a6e1b0733a47`，三端退出 0。
- 归队 + host 死亡 + 暂停叠加通过：`target/gui-v120-shop-rejoin-hostdeath-pause-live/steam-v116-shop-rejoin-hostdeath-20261211T164151-b4a4435-1/report.json`
  - B 延迟归队时 host A 已处于玩家暂停；随后 A 被终止，C 接管并进入系统手操暂停。
  - B 迁移并恢复；由于 C 原本仍处于暂停状态，C 不一定重新打印 `paused=true by=0`，控制器以 C 的 handover pause armed + B 的 `paused=true by=0` 作为恢复点。
  - 恢复后正常战斗；终局 seq=1211 哈希 `e2f8777561e914f0`；A 注入退出 `-1`，B/C 0。
- 归队后真实输入/技能槽位通过：`target/gui-v120-shop-rejoin-input-live/steam-v116-shop-rejoin-input-20261211T165019-09bb2b0-1/report.json`
  - B 在归队后发送带技能的输入，诊断日志 `[input-trace] index=2 cast=Some` 证明上行槽位仍为 2。
  - B 购买技能导致金币降至 3，快照同时保留 `Boots1`；首共享帧 seq=60 哈希 `96fe9bbe433cc0db`。
  - 终局 seq=1524 哈希 `28ed3f2099f22298`，三端退出 0。
- 高刷新率超时已改为墙钟预算（25s），见 §7.3；待真机高刷新率复测。
- 普通 host 静默判活也改为**纯墙钟**：去掉 `CLIENT_STALE_TICKS` 的 OR 条件，避免 120/144 Hz 下在 ~1.25–1.5s 提前触发迁移。新增回归 `host_silence_timeout_is_wall_clock_not_high_refresh_ticks`；`steam_cli_stale_ticks` 仍保留仅作 UI/诊断。

---

## 9. 代码索引

| 内容 | 位置 |
|---|---|
| 心跳解除掉线 / 过渡期拦截 | `net/src/lockstep.rs:1257` |
| `ReconnectReq` 处理 | `net/src/lockstep.rs:1334` |
| 提交战斗恢复快照 | `net/src/lockstep.rs:330` |
| 客户端快速归队步进 | `net/src/lockstep.rs:2045` |
| 客户端接受定向快照 + Resync | `net/src/lockstep.rs:2063` 附近 |
| host `HostGather` | `client/src/main.rs:8264` |
| host `HostVerify` | `client/src/main.rs:8371` |
| 学习期归队握手 | `client/src/main.rs:5755` |
| 战斗期归队握手 | `client/src/main.rs:8668` |
| 安装归队世界 | `client/src/steam.rs:685` |
| 迁移快照收尾 | `client/src/steam.rs:380` 附近 |

---

## 10. 推进状态与下一步

已完成：

- Phase 0：`HostGather` 归队回归。
- Phase 1：Steam `HostGather` / `HostVerify` 统一恢复 gate。
- 墙钟归队超时。
- 三机实测：第一轮 `HostGather`、第二轮 `HostGather`、暂停叠加。

下一步候选：

1. `dropped` / `rejoin_pending` 语义拆分（Phase 2）。
2. 归队 + host 迁移组合实测。
3. 真实 120/144 Hz 客户端复测墙钟超时。
4. 评估是否把同一 gate 扩展到 LAN 商店过渡。

---

## 11. 代码挖掘记录（2026-12-11）

### 11.1 LAN 商店过渡仍未接入同一 gate

- `begin_shop_transition()` 目前只在 Steam host 的 `HostGather` 分支调用。
- LAN `HostGather` 分支没有 `shop_transition`，也没有对应的 `commit_combat_snapshot()`。
- LAN 重连走 `NetLink::try_reconnect()` → `ClientLockstep::rejoin_step()` → `recv_snapshot()`；后者允许 broadcast snapshot 回退。
- 因此 LAN 商店过渡期间的归队仍可能拿到旧快照。当前 Steam 主线不受影响；是否支持 LAN 商店归队需产品/范围决定。
- 相关忽略回归：`audit_rejoin_waits_for_targeted_snapshot` 仍失败，但其覆盖的是旧 `rejoin_step` 路径，不是 Steam 的 `rejoin_world_step`。

### 11.2 低层 ignored 审计回归仍有失败

运行 `cargo test -p net -- --ignored`，11 项仍按预期失败。归队相关可分为：

- `audit_rejoin_waits_for_targeted_snapshot`：LAN `rejoin_step` 仍接受 broadcast snapshot。
- `audit_rejoin_snapshot_without_immediate_resync_stays_unaligned`：快照到达但 Resync 未到时，`rejoin_step` 不主动对齐 `expect_seq`。
- `audit_learning_takeover_preserves_local_purchase_at_same_seq`、`audit_restored_client_config_does_not_undo_host_purchase`、`audit_learning_retarget_resends_unacknowledged_config`：低层配置/接管回滚模型仍失败；但客户端已有 `preserve_local_learning_config`、`preserve_local_shop_config`、`steam_last_sent_cfg.clear()` 等缓解，且对应 active 测试通过。

这些 ignored 项不能简单当作当前 Steam 路径回归；若要修，应先决定修在 net 层还是继续由 client 层保证。

### 11.3 仍需观察

- `dropped` 不再承担“等待归队”，但仍是“掉线/主动离开”的合并状态；若 UI 需要区分两者，需进一步拆分。
- 25s 墙钟预算与理论最坏 `HostGather 15s + HostVerify 15s + 3s` 之间仍可能有张力。
- 普通 host 静默检测已改为纯墙钟；真实高刷新率 GUI 仍待复测。
- 赛后大厅所有权移交导致 A 退出 1 的首轮现象未在后续复现，暂不作为归队判据。
- `steam_rejoin_ticks` 仍按 update 次数控制 `ReconnectReq` 重发频率；高刷新率下会更密，但 host 有回包限速。
