# 版本与兼容性（KTD1 / R22）

## 三套版本号的关系

| 版本 | 位置 | 语义 |
|------|------|------|
| **产品版本** | 根 `Cargo.toml` 的 `[workspace.package] version` | 该版本决定 CLI、daemon、两款桌面、GitHub 标签和 npm 平台包的版本。以仓库版本文件为准。 |
| **npm 根包 SemVer** | 根 `package.json` 的 `version` | DSH 插件与产品同步发布。可选平台包使用同一小版本的兼容范围。参阅[同步脚本](../../scripts/sync-version.mjs)。 |
| **协议版本** | 握手 `protocolVersion` | 破坏兼容的变化需升级主版本。新增能力通过 `features` 开放映射协商。 |

## 版本漂移行为（F4）

- 新客户端 + 旧 daemon：`features` 缺位即回退——DSH 端 declare 流程退回
  报错文案（不再指向 --home，而是提示升级 daemon）。
- `omt doctor` 在线前导输出 `runtime.match: true|false|"unknown"`——
  升级后第一时间可核对「已装二进制 vs 运行中 daemon」（R10）。
- 自动恢复已知工作区需要 `homeDeclareExpectedId`。旧 daemon 缺少这一能力时，桌面跳过自动重开，避免误写替换后的目录。详见[声明与重连](protocol.md)。
- daemon 空闲退出后，下一次拉起使用新二进制。可用[跨版升级演练](../plans/2026-12-25-2330-omt-stable-release-review.md#复现升级演练)核对真实配套程序。

## 平台支持

仅 macOS arm64。Windows 明示不支持；x86_64/Linux 预留模板位但无资产
（见 distribution.md）。

## 迁移面

- pre-U7a `<home>/ui-filters.json`：首次连接一次性导入 daemon 存储
  （写 `dsh:ui` 前缀键，U4），文件改名 `.imported`。
- 裸 `'ui'` bag 键：读回退 + 写穿透，孤儿键不清理。
- per-session recent 键：孤儿化，共享键 `'recent'` 接管。
- cli-credential.json：home 范围拒绝带 requiresRehandshake 提示时删除并
  重新 enroll 恰好一次（U7 动词路径自愈）。

## 行为语料库（corpus）处置

`corpus/scenarios/*.json` 保持语言中立的冻结规范；**Rust leg 为唯一活跃
执行者**（`crates/omt-domain` corpus 测试）。TS leg（`corpus/runner/ts`）
自 U7a 删除 TS core 后退役——按上游 U10b 决策：记录结论为「Rust leg
晋升规范执行者，TS leg 已退役」，不再双跑。

## Harness 兼容矩阵（R-5；版本变更钩子的比对锚点）

每 provider 记录已验证版本与最低已知良好版本；探针 verdict 变化或新版本
验证后更新本表。fixture 语料见 `fixtures/harness/<provider>/<version>/`。

| Provider | 已验证版本 | 最低已知良好 | 备注 |
|---|---|---|---|
| opencode | 1.18.14 → 1.18.32 | 1.18.14 | 工具直声明（等价全 direct）；1.18.14 为 U3 注入实测版本（`mcp_injection.rs` 模块注释） |
| omp | 18.0.9 → 18.12.2 | 18.0.9 | 18.12.2 无 exposure 体系；新增 `--restore`（backlog） |
| pi | 1.0.0 → 1.3.0 | 1.0.0 | exposure:direct 自 1.0 可用；1.3 出现 chunk 事件（adapters 优雅忽略） |
