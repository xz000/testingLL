# Steam 与锁步验证范围

2026-11-20 整理。以下实测发生于 2026-11-18，AppID 908660，使用各轮报告记录的构建。

| 证据 | 已验证的范围 |
| --- | --- |
| [3A-1 基线](../../tools/STEAM_LOCKSTEP_3A1.md#实测记录) | 三机真实 Steam Lobby/P2P，以正式 HostLockstep 和 ClientLockstep 连续提交或消费 600、3600 帧。各 seq 权威输入逐帧一致且恰好一次，两轮协议和自动化均 PASS。 |
| [3A-2 首次单帧拦截](../../tools/STEAM_LOCKSTEP_3A2.md#四次实际运行全部保留) | C 通过正式 ReqFrame 恢复 seq=200；同轮 B/C 此后均停在 218，整体 FAIL。 |
| [3A-2D 后续独立单帧拦截](../../tools/STEAM_LOCKSTEP_3A2D.md#三轮实际结果) | 测试专用 auth-prewarm 模式下，首发 Frame(200) 只对 C 拦截一次。正式缓存补发成功，三端最终各完成 600 帧，协议和自动化均 PASS。 |
| [正式消息分派与 Host 授权](../../LOCKSTEP_RECEIVE_DISPATCH.md) | 统一接收分派的离线回归可查[配置等待保留 Leave](../../net/src/lockstep.rs#L2544)和[快照等待保留配置](../../net/src/lockstep.rs#L2571)。身份校验另见 [Host 授权报告](../../HOST_AUTHORIZATION.md)。 |

## 历史实验索引

下列记录使用各自的实验构建。原始日志、报告、EXE 哈希及审查包保存在各次实验的本地证据目录，源码检出只包含这里的摘要和使用说明。

| 阶段 | 记录 |
| --- | --- |
| 阶段 1 / 1B | [三机 P2P 基线](../../tools/STEAM_PHASE1.md) · [冷启动首包诊断](../../tools/STEAM_PHASE1B.md) |
| 3A-1 / 3A-2 | [权威输入帧](../../tools/STEAM_LOCKSTEP_3A1.md) · [单帧拦截与补帧](../../tools/STEAM_LOCKSTEP_3A2.md) |
| 3A-2B / 3A-2C | [后端与队列诊断](../../tools/STEAM_LOCKSTEP_3A2B.md) · [内部日志及 Relay 观测](../../tools/STEAM_LOCKSTEP_3A2C.md) · [控制时序](../../tools/STEAM_LOCKSTEP_3A2C_APPROVAL_AUDIT.md) |
| 3A-2D / 3A-2E / 3A-2F | [认证预热对照](../../tools/STEAM_LOCKSTEP_3A2D.md) · [仅认证门控](../../tools/STEAM_LOCKSTEP_3A2E.md) · [门控后的退出诊断](../../tools/STEAM_LOCKSTEP_3A2F.md) |

## 历史第 29 和 30 轮对账

用户提供的《testingLL 完整阶段性审计结论与后续规划》§3、§6 记录的是较早源码和候选补丁，下面只按当前工作区确认行为。

- **N-04 的多扫描器结论已过时。** 当前 Host 使用[统一读包路径](../../net/src/lockstep.rs#L1129)，Client 使用 [`receive_one`](../../net/src/lockstep.rs#L1573) 统一解码、验来源、分派。配置和归队两个误吞回归通过。历史约 15 处直接接收不能用作当前改造范围。
- **N-01、N-02、N-05 中有已验证的窄路径修复。** 现行测试覆盖槽位授权、伪 Leave、未经授权的 Takeover、未解码快照不能推进归队基线。客户端迁移还依据 Steam 大厅 owner，并在安装快照后恢复对局；这组离线测试不能覆盖三机迁移的所有到达顺序。[Host 授权](../../HOST_AUTHORIZATION.md) · [快照入口](../../client/src/steam.rs#L244)
- **旧采购回滚探针与当前客户端测试覆盖不同入口。** 旧 `net` 探针仍可让同帧缓存缺失本地购鞋；正式客户端现已在接管和迁移归队时调用 `preserve_local_learning_config`，其直接测试通过，覆盖同回合、同学习阶段、同帧保留本地购买。后续应用正式 Steam 流程验收跨阶段、跨帧和多人并行购买，旧底层探针不能独自判整条链仍然失败。[旧探针](../../net/src/lockstep.rs#L3257) · [客户端对照](../../client/src/steam.rs#L906)

本轮 `cargo test -q --offline --locked -p net --lib` 为 119 通过、16 忽略。另重跑上述一个旧忽略用例，仍触发原断言；真实客户端的配置合并和 owner 授权两项离线测试通过。未重新执行 Steam。未用候选补丁文件来认定已合入。

权威输入逐帧一致只验证了锁步输入链路。正式 World 三端独立模拟、完整 GUI 对局、迁移后恢复和连续重开应当分别验收。3A 历史各轮保留自己的 FAIL/PASS 和原始日志，遇到再现问题按 run ID 回查。
