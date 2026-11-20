# 阶段 1B：历史样本复盘（进行中）

三轮均基于 commit 21f4851885280a59c96137bc074bc8fe1ca0c0d9 的 dirty 工作区；EXE SHA256 583493571E7DB700B6BB35C1A591C4FCAEE8E911C954477A744B9B8157E6D84A，DLL EB17909A76668CF9AE0B92A618A34A50F6C73D3A6787CB4DD8CE36A8B10BFB75。各时间为该进程启动后的单调秒，不可跨机器直接相减。

| 轮次 | A 关键事件 | B 关键事件 | C 关键事件 |
|---|---|---|---|
| 020736 FAIL | identity .087；lobby .921；roster 5.539；go 11.917；向 B/C seq0 11.921/11.929；二者 Connecting 11.940，21.929/21.930 均 MiscTimeout；46.925 离房 | identity .079；lobby 4.902；roster 7.381；go 15.410；B→C 收 PONG 16.635；A 会话 MiscTimeout 25.429；49.779 membership_changed | identity .083；lobby 5.436；roster 5.437；B 请求回调 14.027；收 B seq0 14.632 并回；go 19.524；A 会话 MiscTimeout 29.535；47.872 membership_changed |
| 020929 PASS | identity .084；lobby 1.976；roster 5.512；go 8.238；B/C seq0 8.243/8.252；B/C Connected 12.369/11.889；B/C PONG 12.432/11.921 | identity .078；lobby 4.096；roster 5.930；go 9.806；C Connected 10.890；A Connected 13.058，收 A Ping 并回 13.080 | identity .080；lobby 5.175；roster 5.176；B 请求 9.672，A 请求 10.048，go 10.219；收 B Ping 10.251，收 A Ping 11.927 |
| 021056 FAIL | identity .093；lobby .864；roster 3.552；go 6.777；向 B/C seq0 6.783/6.796；二者 16.794 MiscTimeout；41.787 离房 | identity .081；lobby 2.868；roster 4.010；go 8.444；B→C PONG 9.423；A MiscTimeout 18.470；43.265 membership_changed | identity .081；lobby 3.331；roster 3.332；B 请求 8.201；收 B Ping 8.758 并回；go 9.276；A MiscTimeout 19.285；42.637 membership_changed |

因果：两次失败均为涉及 A 的两条连接失败、B/C 正常，报告只返回首个检查到的 B 超时；A 离房之后其他端才观测成员变化。成功轮 A 和 B 对彼此首次消息双向有回复。C 可能在 go 之前处理 B 消息；READY 只表明成员列表确认，且控制器顺次下发 go，不是严格同时冷启动。

历史 send_accepted 来自 Transport::send_to，可能是本地排队，非 SDK 结果或送达凭据；当时无 accept 返回日志；无请求日志不证明会话请求未发生，因为双方主动发送时可隐式接受。先前 session callback 经 steamworks 0.13 的 session_request_callback 注册，库中忘掉 callback handle 而由 client 内部保留；不能从现有数据证明存在生命周期错误。代码确实对所有入站会话调用 accept，没有按 Lobby 成员筛选，accept 返回值原先未记录。

成功轮 A stderr 一次 steamnetworkingsockets_internal.h (769): !IsLocked()，在最后一条 LobbyDataUpdate 之后；stderr 和 JSONL 未共享单调时钟，无法定位回调、收发或清理的确切阶段。没有调用栈，原因未确定。两轮失败无该文本。

SDK 文档：出站发送可隐式接受待处理请求；Accept 返回 false 可表示无待处理或现存会话；GetSessionConnectionInfo 是快照，空闲超时/对端主动关闭不一定有回调。https://partner.steamgames.com/doc/api/ISteamNetworkingMessages

本轮当前仅增补 transport 的 accept 返回与 SDK send 返回诊断；未完成冷启动/预热屏障、诊断收尾及角色轮换，也未执行新的实机实验。不要把本文件视作阶段 1B 验收。
