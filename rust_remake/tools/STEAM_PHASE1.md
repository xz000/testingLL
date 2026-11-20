# Steam 三机阶段 1

本工具复用 `SteamSession`、`SteamTransport`，固定 AppID 908660；不启动世界和帧同步。A 为本机，B/C 为 SSH 别名 `PC-B`、`PC-C`。B/C 需保持对应用户的 Steam 桌面会话已登录；SSH 启动临时交互式计划任务，结束时注销。执行前确认三个 SteamID 按 A、B、C 顺序配置正确。

在 rust_remake 目录执行：

```powershell
cargo build -p net-steam --features steam --example steam_phase1 --offline
$steamIds = @((Read-Host 'PC-A SteamID'), (Read-Host 'PC-B SteamID'), (Read-Host 'PC-C SteamID'))
.\tools\steam-phase1.ps1 -Rounds 3 -SteamIds $steamIds
```

需在 `target/debug/steam_api64.dll` 预先放好项目使用的 Steam API DLL；每轮结果在 `target/steam-phase1/<run_id>/`，控制器结束时自动 SCP 回收。单独重新判定：`python tools/steam-phase1-report.py target/steam-phase1/<run_id>`。B/C 临时目录位于其 SSH 用户目录，以 run_id 命名；控制脚本 `node.ps1 -Action Status` 查询、`-Action Stop` 停止该次任务。各轮保留文件供检查。

JSONL 每行含 UTC Unix 毫秒、进程单调微秒、run_id、节点、commit、AppID、事件和详情；机器间墙钟不可用于单向延迟。每个方向 100 条，序号 0–99，512 字节确定性载荷，每条请求最多等待 35 秒；记录进程单调时间计算的 RTT 和本次应用负载速率，该速率受逐条确认和发送节流影响，不代表链路容量。发送接受并不证明送达；报告交叉核对六方向发送、接收及应答，缺日志、非零退出、身份不匹配或缺序号均 FAIL。状态轮询和会话失败/请求回调用于诊断，不保证捕获所有瞬时状态。Steam SDK 异常记录为警告，须人工排查。

协议采用独立测试载荷：魔数、run_id、发送与目标节点、类型、序号、确定性载荷；真实来源由 Steam identity 核对。单一 recv_from 入口送入分派器；未知类型、格式错误、意外 SteamID、run_id 或内容错误、重复及乱序均 FAIL。

## 阶段一发现的正式锁步问题

阶段一曾复现配置等待吞掉 `Leave`。当前正式接收路径已统一分派，`audit_cfg_wait_preserves_host_leave` 已加入默认回归。参见 [Lockstep 接收实现](../net/src/lockstep.rs)。

## 已执行结果（2026-11-18）

三轮正式版 run_id 020736 / 020929 / 021056 分别 FAIL / PASS / FAIL；失败均有 A 请求 B 的 seq 0 超时，其余端在 A 离房后报告成员变化。PASS 一轮六方向各 100 次，出现 SDK !IsLocked 警告。此前单独一轮也通过。尚无法宣称三轮稳定通过；超时根因未确定。未运行锁步、世界、迁移或断线恢复实机测试。工作区 dirty，commit 无法单独重现构建，报告记录各机器 EXE / DLL 哈希。
