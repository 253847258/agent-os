# ExecutionEngine 契约测试（文本稿）

同一套用例分别跑 PiDurableEngine 与 PiRpcEngine：
1. startRun 的 RunHandle 可 wait()，重复 wait 幂等。
2. events() 在 settled 后不再有新事件；error 后不自动重试超上限。
3. cancel 后无副作用，重启不自动恢复。
4. 宿主不给 approvalGrant 的 change 步骤不得执行。
5. resume 同一 runId 两次不产生两份副作用。
6. 用量累计与宿主计量误差可接受。

## Pi RPC 实现三要点（SPIKE-1 实证，M1 落地到 engine-pi）
1. 等 `agent_settled`（非 `agent_end`）判定结束。
2. 容忍并记录 `extension_ui_request`/`extension_ui_response`（如 MCP notify），不当协议错误。
3. 逐条读 stdout、按 LF 分帧；`prompt` 响应只表示「已接受」，完成以事件流为准。
