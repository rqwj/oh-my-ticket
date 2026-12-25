# 工单统计验收

在当前工作区独立完成 TICKET-0001，不派发子任务。

1. 用当前工作区的 homeId，通过 OMT MCP 的 node__get 读取 TICKET-0001，用 node__update 将其状态改为 in_progress。
2. 运行 `node --test summary.test.mjs`，仅修改 summary.mjs，重新运行测试。
3. 测试全部通过后，用 node__update 将工单改为 done，再读回确认。若 OMT 工具不可用或权限不足，继续完成代码部分，明确汇报未完成的工单操作。不要直接修改 .omt、配置或测试。
4. 用中文简述修改、测试通过数和读回的工单状态。

## 需求

实现 summarize(items)，返回 { total, done, remaining, percent }。每条记录有 id 和 status。相同 id 只算一次，以数组中最后一条为准。仅 done 算完成，其他状态均计入剩余。完成百分比四舍五入到整数，空列表返回四个 0。不要修改输入。无需安装依赖或联网。
