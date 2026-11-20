# S012B 凤凰冲刺 重写计划（按 098c）

> 2026-11-10 复核：本文件为历史计划，关于发弹后可持续触发等结论已过时；`UB → JO → HO → AA/PB` 表明发弹会立即结束相关状态。以 `MOVEMENT_PHOENIX_AUDIT.md` 的新证据和原始 JASS 为准。

> 状态：**已实施**（2026-10-17；`651b208` 主体 + `61f0ea2`/`4eb332f` 方案 C/效果优先 + `cf09a08` HUD；协议 **68**）。
> 目标：把当前“直线 dash 近似”改成 098c 的 **固定时长、可点地转向、结束时保留速度** 的凤凰冲刺。
> 会改模拟与输入协议；已从 66 升到 **68**。

## 1. 098c 真值（`war3map.j`）

### 1.1 开始：`WB`

```jass
if not kr[ri] then
    call bO(ii, 20, TX, TY)          // 初速度：+20/tick ≈ 667/s，方向 = 点击点
    call IssueImmediateOrderById(...)
    call SetUnitFacing(...)
    call JO(true, ii, true, 7331, false, 0)
    set kr[ri] = true
    set Jr[ri] = CreateTrigger()     // EVENT_UNIT_ISSUED_POINT_ORDER -> UB
    // 3.1 * jn[ri] 秒后 -> PB
endif
```

- 初速度 **20/tick ≈ 667/s**；
- 持续时间 **`3.1 × jn` 秒**（`jn` 是持续时间倍率，不是时间精通）；
- 期间**每次点地**触发 `UB`。

### 1.2 转向：`UB`（每次新点地）

```jass
set wB = SquareRoot(Q*Q + S*S)       // 当前每 tick 速度
if Fr[gX] then                      // 风步状态
    call tB(gX, orderX, orderY)     // 生成凤凰弹
    call JO(...7331...)
else
    call bO(gX, 18*Pow(.5, wB/20), orderX, orderY)
endif
```

- 普通状态：**追加**速度  
  `18 × 0.5^(当前每 tick 速度 / 20)`；
- **不是覆盖**；速度越快追加越少；
- 只在**新的点地指令**触发，不是每帧持续触发；
- 目标点只决定方向，**没有最大施法距离/clamp**。

### 1.3 风步分支：`tB`

```jass
set ev[Nb] = 1.4*(1+.1*ei[id])       // 生命 1.4*(1+.1×时间精通)
speed = 1000；radius = 44
Xv = Wr + wr
// 伤害 handler ea/xa；当前 Rust 侧按 4+0.5*(R+E 等级) 近似
```

- 只有 `Fr[gX]`（风步）时才生成；
- 普通凤凰状态**没有** `tB` 弹体。

### 1.4 结束：`PB`

```jass
call DestroyEffect(oe)
call DestroyTrigger(Jr[id])
set kr[id] = false
```

- **只结束状态**，不清 `Q/S`；
- 所以结束后角色保留当前速度继续移动/滑行，不会急停；
- 没有“20% 余速”这类二次缩放（那是 S012A 的 `CR`）。

### 1.5 伤害结论

- `CA` 的伤害分支只检查 `Hr`（S012A）；
- S012B 在普通状态**没有直接接触伤害**；
- 伤害来自风步状态下的 `tB` 弹体。
- 当前 Rust 给 Phoenix 设置的 `p.kick`（接触伤害/击退）需要移除或确认（按 098c 应移除）。

## 2. 当前 Rust 实现与差距

当前 `world.rs` 的 `W098bUtilKind::Phoenix`：

```rust
let dist = stats.max_distance * ei_mult(false);
let dur_s = (dist / speed).max(dur);
p.push(dir * speed, dur_s);
p.kick = Some(Kick { ... });
p.phoenix_remaining = dur;
```

差距：

| # | 当前 | 098c |
|---|---|---|
| 1 | 持续时间固定 `3.1` | `3.1 × jn` |
| 2 | 转向**替换** `control.vel`，且 `set_target` 每帧都执行 | 每次**新点地**才**追加**速度 |
| 3 | `cast_range_limit` 对 B 做距离 clamp | 无距离限制 |
| 4 | `cast_max_distance` 对 B 乘时间精通 | 主凤凰不吃 `ei` |
| 5 | 结束 `control` 到期后 `cur_vel=0`（burning=false） | 保留当前 `Q/S` 继续走 |
| 6 | `p.kick` 接触伤害/击退 | 普通状态无直接伤害；仅风步 `tB` |
| 7 | `phoenix_shots` 已有雏形 | 与 `tB` 对齐（生命/伤害/半径/速度） |

## 3. 设计草案

### 3.1 状态

复用现有字段，尽量不新增快照字段：

- `Player.phoenix_remaining: Fix64`（已有）：剩余持续时间；
- `Player.control: Option<Control>`（已有）：凤凰期间的速度载体；
  - `remaining = 3.1×jn`；
  - `decay: false`；
- `PlayerInput.phoenix_order: bool`（**新增，运行时输入字段**）：本 tick 是否有新的点地指令。

不改 `Control` 结构，避免快照格式变化；只加输入字段。

### 3.2 开始（cast effect）

1. 方向 = 指向点击点；
2. `p.control = Some(Control { vel: dir*667, remaining: 3.1*jn, decay:false })`；
3. `p.phoenix_remaining = 3.1*jn`；
4. **不**设置 `p.kick`、**不**设置 `burning`；
5. 清 `move_target`；不 clamp 目标距离。

### 3.3 转向（每 tick 输入阶段）

在现有 `phoenix_remaining > 0 && control.is_some()` 分支中：

- **只有 `pi.phoenix_order == true` 才执行**（新点地）；
- 普通状态：
  ```text
  v_tick = |control.vel| * 0.03
  imp = 18 * 0.5^(v_tick / 20)
  control.vel += dir * (imp / 0.03)     // 追加，不是覆盖
  ```
- 风步状态（`windwalk_state > 0 && !charging`）：生成 `phoenix_shots`（tB），不追加位移；
- 分支结束 `continue`，避免本次 `set_target` 再覆盖普通 `move_target`。

### 3.4 结束

在 `tick_buffs` 的 `control` 到期处：

- 若 `phoenix_remaining > 0`（Phoenix 状态）：
  - `cur_vel = control.vel`（**保留速度**）；
  - 不要走 S012A 的 20% 余速逻辑（`burning=false`）；
- `control=None`；`phoenix_remaining` 随后归零；
- 之后由普通移动/冰面减速接管。

### 3.5 范围与指示线

- `cast_range_limit(S012, alt=true, ...) -> None`（B 无距离 clamp）；
- `cast_max_distance(S012, alt=true, ...) -> None`（指示线跟随鼠标/只表示方向）；
- S012A 保持现状（700×(1+.1时间精通)，clamp）。
- 客户端 `skill_aim_hint` 对 B 返回 0 时，现有绘制自然不截断。

### 3.6 输入边沿

- `PlayerInput` 新增 `phoenix_order: bool`；
- 客户端右键时设置 `pending_phoenix_order = true`；
- `local_player_input()` 取走并写入 `phoenix_order`（与 `pending_cast` 同模式）；
- `netcode::encode/decode_player_input` 增加 1 字节；
- 协议 **67**（运行期输入格式变化，不是快照字段）。

> 为什么不靠 `set_target` 变化判断：锁步输入每帧持续发送同一个 `set_target`；098c 只在 `EVENT_UNIT_ISSUED_POINT_ORDER` 时追加，必须显式边沿。

## 4. 实施步骤（每步一个 commit）

1. **输入边沿**：`PlayerInput.phoenix_order` + netcode + client pending flag + 单测往返。
2. **B 范围/指示线**：`cast_range_limit`/`cast_max_distance` 对 S012 alt 返回 None；不影响 A。
3. **状态机**：Phoenix 开始/转向/结束按 §3 改；移除 `p.kick`；保留速度；`jn` 时长。
4. **风步 tB 核对**：生命/伤害/半径/速度与 JASS 一致；必要时修正。
5. **单测**：
   - `phoenix_duration_scales_with_jn`；
   - `phoenix_new_order_adds_velocity_once`（同一 tick 多个 set_target 不追加，只有 phoenix_order 才追加）；
   - `phoenix_end_preserves_velocity`（结束不归零、无 20%）；
   - `phoenix_b_has_no_range_clamp`；
   - `phoenix_windwalk_spawns_tb_projectile`；
   - netcode `phoenix_order` 往返。
6. **协议 67** + 文档（台账/审计/HANDOFF）。

## 5. 风险

| 风险 | 说明 | 对策 |
|---|---|---|
| 输入边沿丢失 | 锁步下右键频率/网络缓冲 | `PlayerInput` 显式 flag；每帧发送；单测 |
| `control` 与普通移动冲突 | 凤凰期间 `set_target` 仍会写 `move_target` | 转向分支 `continue`，跳过普通移动 |
| 结束速度与冰面/刹车模型 | 098c `Q/S` 保留；我们转 `cur_vel` 后由现有模型衰减 | 单测地面/冰面各一条 |
| `jn` 来源 | 冲撞/凤凰时长倍率 | 用 `p.jn()`；确认 buff/物品生效 |
| 风步 `tB` 伤害 | handler 未完全反编译 | 先按现有 `4+0.5*(R+E)` 近似，标注待核 |
| 协议兼容 | 输入格式 +1 字节 | 升 67，两端同时更新 |
| S012B 指示线 | 无距离限制，目标只表方向 | `max_dist=0`，画到鼠标；不再显示截断/红圈 |

## 6. 需要拍板的细节

1. **普通凤凰是否真的没有直接接触伤害**？（按 `CA` 只有 `Hr` 分支，判断为没有；需你确认是否按此重写。）
2. 结束保留速度时，地面/冰面都保留（098c 是）；是否接受“结束后还会滑一段”？
3. 指示线是否接受“B 不显示最大距离，只画方向线”？
4. 协议 67 是否现在就要升（联机两端同步更新）。

## 7. 结论

S012B 不是“改一个时长”，而是**输入边沿 + 状态机 + 范围/指示线 + 结束速度**的组合改动。建议按 §4 的 5 个 commit 小步实施，每步 `check.ps1` + 单测，最后真机验证“点地转向、时长、结束滑行、风步弹体”。

## 8. 实施记录

- `651b208`：输入边沿 / 状态机 / 无 clamp / 结束保速 / 移除 kick 主体。
- `1469184`（手感修正）：Phoenix 的 `control.vel` 每 tick 先按地面 `0.96^(5/9)` / 冰面 `0.98^(5/9)` 衰减，再移动；初始速度改为 `cur_vel + dir×667`（追加现有 Q/S）。
- `61f0ea2`（方案 C）：Phoenix 改用 `cur_vel` + 专用移动分支，恢复普通移动的 `Y/z`/冰面转向；不再用 `control`。
- `cf09a08`（HUD）：`phoenix_remaining>0` 时状态图标行显示「凤」（橙色），与疾风步/熔岩靴等状态一致；纯客户端。
- `4eb332f`（效果优先）：删除 Phoenix 专用摩擦分支，速度/位置复用普通地面/冰面移动；协议 68。

## 9. “自然衰减”语义（重要，避免再误改）

### 9.1 098c 的移动方程

地面（`ua != 3`，未定身）：

```jass
Q = (Q - Y) * .96
S = (S - z) * .96
// 然后把 Y/z 设为朝当前移动指令的速度（gv），再加回 Q/S
```

- `Q/S` = 当前每 tick 速度；
- `Y/z` = **朝当前移动指令**的“正常走路速度”；
- 所以 `.96` 衰减的是**超出正常走路速度的那部分**（冲刺/击退/外部冲量）；
- 没有移动指令时 `Y=z=0`，速度整体每 tick ×0.96。

冰面：`Q/S × .98`（或朝实际朝向的转向式加速），没有 `Y/z` 回填。

S012A 冲刺额外有 `Hr`：

```jass
if Hr then
    Q = Q + U   // U = hr = Gr*(1-.96)
end
```

`U/w` 正好补偿 `.96` 的损失，所以 S012A 冲刺不会自然减速。

### 9.2 Phoenix 没有 `Hr`

S012B 只设置 `kr`，**不设置 `Hr`**，所以：

- 走普通 `Q/S` 分支 → 每 tick ×0.96（冰面 .98）；
- 初速度 `bO(ii,20,...)` 是 **+20/tick ≈667/s**；
- 没有 `U/w` 补偿 → 不点击时速度自然衰减；
- 每次新点地 `bO` 追加 `18×0.5^(v/20)`（v 为当前每 tick 速度，速度越快追加越少）；
- 3.1×jn 秒后 `PB` 只结束状态，**不清 Q/S**，剩余速度继续按普通移动衰减。

数值直观：

- 初速 20/tick；
- 3.1 秒 ≈103 个 0.03s tick，`20×0.96^103 ≈ 0.4/tick`（≈12/s）；
- 不点击时总位移约 `20/(1-.96) ≈ 500` 单位；
- 想维持速度/距离，必须**在窗口中继续点地**追加 `bO`。

这就是为什么严格按 098c 的 Phoenix 会显得“前段还行、后段很慢”：它是**衰减型冲刺**，不是 3.1 秒恒定速度 dash。

### 9.3 我们采用的实现（方案 C，已实施）

- Phoenix 已从 `control` 改为 `cur_vel` + 专用移动分支；
- `step_velocity` 的 Phoenix 分支：
  - 地面：`(cur_vel - walk) × 0.96^(5/9) + walk`；
  - 冰面：`cur_vel × 0.98^(5/9)`；
  - 然后 `pos += cur_vel*dt + kb + pull`；
- 每次新点地同时设置 `move_target`，因此 `walk`（Y/z）会参与，和 098c 的普通移动分支一致；
- 初始速度：`cur_vel += dir × 667`（追加现有 Q/S）；
- 结束：`phoenix_remaining` 归零后 `cur_vel` 保留，交给普通移动继续衰减；
- 这样不再跳过 `Y/z`，也保留了自然衰减。

### 9.4 凤凰不会自动进入风步

按 098c 代码：

- `WB` **不设置** `Fr`、`gr`、`Agho`；
- `Fr` 只由 S010B（风步·隐身）的 `IB` 设置，`AA` 清除；
- `UB` 里 `if Fr[gX]` 才生成 `tB` 凤凰弹；
- 所以 Phoenix **不会自动进入风步**；只有已经处于 S010B 风步时，点地才会发 `tB`。

如果希望“Phoenix 自动进入风步”，那是**新增设计**，不是 098c 行为，需单独拍板。

### 9.5 方案选择记录

- **A（严格 098c）**：保留自然衰减；靠连续点地维持速度/距离；
- **B（手感优先，偏离 098c）**：降低衰减（如 0.98）或给一个短暂恒速段；
- **C（结构优先，已实施 `61f0ea2`）**：Phoenix 使用 `cur_vel` + 专用分支，完整复用普通移动的 `Y/z`/冰面转向；

记录：**不要为了“看起来更快”直接把衰减删掉**——那会让 Phoenix 变回恒速 dash，偏离 098c。

## 10. 关键结论：衰减是“全局地面/冰面摩擦”，不是 Phoenix 专属

用户 2026-10-17 的判断是对的：098c 的 `.96` / `.98` 是**全移动系统的地面/冰面摩擦**，不是 Phoenix 技能效果。

- 所有玩家 `Q/S` 都走这套（走路、击退、Phoenix……）；
- S012A 因为有 `Hr`，用 `U/w = Gr*(1-.96)` **抵消**地面摩擦，所以冲刺不衰减；
- Phoenix 没有 `Hr`，只是“借用”了这套全局摩擦；
- 它同时包含 `Y/z` 朝移动指令的回填，所以不是纯指数衰减。

因此，**把 `.96/.98` 直接搬进 Phoenix 分支是模型混用**：  
我们的普通移动使用 `ACCEL/DECEL/move_toward`（地面）与 `ICE_DECAY`/低加速（冰面），与 098c 的 Q/S 曲线不同。再把 `.96/.98` 叠上去，就会出现“同样数值但手感和普通移动不一致”的怪感。

### 10.1 效果优先的 Phoenix 移动语义（建议方案）

Phoenix 应被视为：**一个 3.1×jn 秒的可转向加速窗口**，而不是独立的一套 Q/S 摩擦。

1. 开始：`cur_vel += dir × boost`（boost 约 667/s，可按手感调）；
2. 每次新点地：`cur_vel += bO 冲量`，并设置 `move_target`；
3. 移动：**完全走普通移动的地面/冰面逻辑**（不额外乘 `.96/.98`）；
4. 结束：清 `phoenix_remaining`，速度按普通移动自然衰减；
5. 冰面自然更滑，地面自然更快停——由**现有地形模型**区分，而不是在 Phoenix 里复制常量。

需要调的只有：
- `boost`（初速）；
- 每次点地追加量（`bO` 换算）；
- 可选的地面 `DECEL`/冰面 `ICE_DECAY` 是否要单独给 Phoenix 一个临时系数。

### 10.2 待拍板

- 采用 **10.1 效果优先**，还是保留当前“Q/S 衰减近似”？
- 若采用 10.1，地面普通 `brake` 可能让 Phoenix 停得比 098c 快；是否接受，或给 Phoenix 一个单独的临时摩擦系数？
- 这些改动只影响模拟，需再升协议。

## 11. 状态核实：Phoenix 是否进入风步/幽魂/隐身？（2026-10-17）

结论：**不会**。`WB` 只设置 `kr`（Phoenix 状态），不设置 `Fr`/`gr`/`Agho`/`Stealth`。

逐项证据：

| 状态/机制 | 098c 设置点 | Phoenix 是否触发 |
|---|---|---|
| **风步 `Fr`**（S010B 隐身） | `IB` 设 `Fr=true`；`AA` 清除 | **否**（`WB`/`UB`/`PB` 均不改） |
| **风步冲锋 `gr`** | `IB` 设 `gr=true` | **否** |
| **隐身 `Agho`** | `IB` 添加 ability | **否** |
| **幽魂/TimeShift 复制体** | `GC` 的 `F[IR]` | **否**（Phoenix 不改 `le`/`IR`） |
| **Phoenix `kr`** | `WB` 设 `true`；`PB` 设 `false` | **是**（唯一状态） |

相关交互：

- **`tB` 凤凰弹只在已有 `Fr` 时触发**：`UB` 的 `if Fr[gX] then tB`；Phoenix 本身不制造 `Fr`。
- **`kr` 只影响**：
  1. `WB` 防重入；
  2. `UB` 点地转向/`tB`；
  3. `PB` 结束；
  4. 098c `Denied` 的 “特殊状态” 判定（`kr[Vv[gX]]`，`mC`/`qC`/`QC` 的链断开条件）。
- `kr` **不参与** 隐身判定、受击目标选择、仇恨或其他“幽魂”系统。

Rust 对应：

- `phoenix_remaining` 只用于转向/结束/`Denied` 特殊判定；
- `stealth()` 只看 `BuffKind::Stealth`，Phoenix 不添加；
- 因此当前/重写后的 Phoenix 都不应自动隐身或进入风步。

如果原版体验中有“凤凰自动进入风步”的观感，那更可能是 **S010B 风步本身**或残影/特效造成的视觉混淆，而不是 Phoenix 状态机的行为。

## 12. Phoenix 的地形归属（2026-10-17 结论）

结论：**Phoenix 既不是“独立的一套冰面式系统”，也不是“不分地面的特殊模式”；它走的是普通移动分支，因此同时区分普通地面和冰面。**

依据：

- 098c 移动循环 `DA` 的第一层分支是 `ua[gX]`（地形）：
  - `ua==3` → 冰面分支（`.98`、低转向/滑行）；
  - 否则 → 普通地面分支（`.96` + `Y/z` 走路速度回填）；
- Phoenix 只设置 `kr`，**不修改 `ua`**，也不改地形；
- Phoenix 没有 `Hr`，所以不会走 S012A 的 `U/w` 补偿分支；
- 因此 Phoenix 的 Q/S **同样经过地面/冰面的普通摩擦**，只是额外有 `bO` 冲量与 `UB` 转向。

所以正确的结构是：

```text
Phoenix = 转向窗口 + 速度冲量
移动摩擦/地形 = 现有普通移动系统（地面 .96 类、冰面 .98 类）
```

不是：

```text
Phoenix = 一套单独的摩擦/冰面式系统
```

### 12.1 对当前实现的含义

我们当前在 `step_velocity` 里给 Phoenix 单独写了一个分支，并手动乘 `.96/.98`；这其实是在 **普通移动系统之外又造了一套摩擦**，也就是“图层放错了”。

正确方向：

1. Phoenix 只负责：`phoenix_remaining`、`bO` 冲量、`move_target`（转向）；
2. 速度/位置推进交给**现有普通移动分支**（地面/冰面自然区分）；
3. 不再在 Phoenix 分支里复制 `.96/.98`；
4. 如果普通地面 `ACCEL/DECEL` 让 Phoenix 感觉太短，应调 **boost/临时加速参数**，而不是再引入一套摩擦。

### 12.2 需要确认

“现有普通移动系统”本身是地面加速/刹车、冰面滑行的模型；Phoenix 注入 boost 后：

- 地面：boost 会按普通地面 ACCEL/DECEL 收敛；
- 冰面：boost 会按冰面衰减/低加速继续滑。

这是否就是你要的“效果优先”？如果是，下一步就是**删除 Phoenix 专用摩擦分支**，把 boost/转向接回普通移动。

### 12.3 实施（`4eb332f`，协议 68）

- 已删除 `step_velocity` 里的 Phoenix 专用 Q/S 摩擦分支；
- Phoenix 现在只负责：`phoenix_remaining` 窗口、`bO` 冲量、`move_target` 转向；
- 速度/位置完全由现有普通移动分支处理（地面 ACCEL/DECEL、冰面 ICE_DECAY/低加速）；
- 结束不再需要特殊保速逻辑：`cur_vel` 自然交给普通移动；
- 测试改为普通移动语义（无专用 `.96/.98` 断言）。

## 13. “点一下”后到底冲不冲向目标点？（2026-10-17 核实）

结论：**取决于点的是“施法”还是“点地移动指令”。**

098c `WB`（施法）：

```jass
call bO(ii,20,TX,TY)                 // 给一次初速
call IssueImmediateOrderById(F[ii],$D0004) // 发 Stop 命令
```

- **施法那一下**会给一次 `bO` 初速，然后 **Stop**；
- 它不会把施法目标点变成持续移动目标；
- 所以“只按一次技能键/只点一次施法”本质上是**一段带衰减的冲刺**，不是一直追着施法点跑。

098c `UB`（Phoenix 期间**新的点地指令**，即右键移动）：

```jass
call bO(gX, 18*Pow(.5,wB/20), orderX, orderY)
```

- 除了追加 `bO` 冲量，这条点地指令本身仍然是单位的普通移动指令；
- 单位会继续朝该点走（普通走路速度），`PB` 结束后也不会自动取消这个移动指令；
- 因此：**右键点一下之后，会继续朝目标点移动**；但速度会从 boost 回落到普通走路速度，不是 3.1 秒全程高速。

### 13.1 我们的实现对应

- 施法：`cur_vel += dir×667`，**没有**设置 `move_target` → 与 098c 的“初速 + Stop”一致，是一次冲刺；
- `phoenix_order`（右键点地）：追加 `bO` 并设置 `move_target` → 普通移动会持续朝目标点走，3.1 秒后也不取消（和 098c 一致）。

所以如果你观测到“点一下只冲一小段”，很可能是：

1. 只点了**施法**，没有在 Phoenix 期间右键点地；或
2. 右键点了，但 boost 很快被普通地面 `DECEL` 吃掉，剩下的是普通走路速度。

### 13.2 如果要“施法点也持续追过去”

那是**偏离 098c**：098c 施法后会 `Stop`，不会把施法点当移动目标。  
可以作为手感选项讨论，但不应混入“对齐 098c”。
