# DSH 插件开发注意事项（OMT 实战沉淀）

> 来源：oh-my-ticket 插件 0→1 全过程（M0–M6 + 后续迭代至 v0.2.16）。
> 每条都是实测结论或踩过的坑，附证据位置。基础调研见根目录 `RESEARCH-dsh-ticket-plugin.md`。

---

## 一、加载与打包

### 1.1 外部插件的加载路径

- 官方路径：**bundle（`dsh.bundle` manifest + cordis.patch.yml）+ profile（`dsh plugin add`）**。插件行按**包名**引用。
- **client 插件必须能从 profile 目录按包名解析**——`ClientModuleRegistry` 用 `createRequire(ctx.baseUrl)` 找 package.json。`--patch` 绝对路径行只对 host 插件有效，对 client 插件的发现无效。
- 开发期依赖用 `link:` 指向 DSH 源码 checkout（npm 上 `@deepseek-ai/*` 是 0.0.1-rc.1，远落后于源码 0.1.0-rc.5，**不要用 npm 版本**）。

### 1.2 打包自包含

- host 半构建产物要**全内联**（tsdown `external: []`）：defineTool（dsh-tools）、schemastery 是纯库，无跨插件运行时身份，内联后安装即运行，不依赖 profile 侧的包解析。
- client 半：**平台模块必须 external**（react、cordis、ui-slots、ui-primitives、`dsh-client-runtime/client` 等，见 `packages/client/web/src/platform.ts` + RUNTIME_STORE_EXEMPTION），其余一律 inline——require 到表外模块必崩。
- client bundle 形态：CJS 闭包工厂，`window.__ModuleLoader__.load({id, factory})` 包裹（banner/footer）。

### 1.3 安装与升级

- **同名 tarball 重新 `dsh plugin add` 不会刷新内容**（file: 依赖按 spec 字符串去重）。每次发版必须 bump 版本号产出新文件名。
- **插件集合变更需要重启**：组合在启动时完成；包元数据按名缓存永不过期；只有 profile/home 的 `cordis.patch.yml` 编辑会被 watch 热重放。HMR 只管已注册条目的 bundle 内容变化。

### 1.4 开发回路

- client 改动：`tsdown --watch` 重建 `lib/client.js` + **刷新页面**（index tap 每次渲染注入最新图，rev 防缓存）。
- host 改动：必须重启实例。
- 多实例开发**必须隔离 DSH_HOME**（`DSH_HOME=~/.dsh-omt pnpm dsh ...`）——两个实例共享 sessions home 会同写 session 日志，seq 撞号导致 "corrupt session log"（本仓库 `scripts/repair-session-log.mjs` 是修复工具）。
- desktop 多实例/多 worktree 开发：debug 构建设 `OMT_ALLOW_MULTI_INSTANCE=1` 跳过 single-instance 守卫（release 不受影响），与上面的 `DSH_HOME` 隔离配合使用。**并须为每个实例单独设 `OMT_RUNTIME_DIR`**（如 `OMT_RUNTIME_DIR=~/.omt-run-ws1`）——共享 runtime dir 时，第二个实例的启动 demote 会把首实例仍在运行的 Live agent 降级（F-U2-9；U10 pid liveness 落地后缓解）。

---

## 二、Client 插件（slot 体系）

### 2.1 组合纪律

- 唯一组合 API：`ctx.slots.register({ name, children?, store?, inject?, locale?, priority?/id?/order?/key?/select? }, Component)`；延迟/条件挂载用 `ctx.slots.inject(name, () => register(...))`（返回 disposer）。
- kind 语义：**single**（遮蔽，priority 数字小者胜）、**list**（可加式并列）、**keyed**（按键派发）、**chain**（首个 select 非空者胜，见 2.4）。
- 组件只见 props 不见 ctx；跨包不 import，只走 slot/RPC。

### 2.2 状态管理

- 状态放 apply 闭包的 `createSnapshotStore`（platform external `@deepseek-ai/dsh-client-runtime/client`），经注册的 `inject: () => ({ hooks: { x: store }, ...callbacks })` 暴露；组件得到 `useX` 选择器 hook。
- 同一 store handle 只能注册在**一个 scope**（root/session 冲突会抛错）；session 作用域组件要数据就走 hooks 通道，不要试图共享 root store。
- `persist: { name }` 选项即可持久化到刷新后（抽屉宽度/折叠状态就是这么做的）。

### 2.3 details 面板（右侧）

- DSH Web 0.2.1-rc.2 和 0.3.0-rc.4 用 `shell.overlay` 按需挂载右侧工单浮层。根浮层没有框架分配的会话，修改操作必须沿用读取文档时的会话和工单库。关闭时释放浮层和工具行监听。
- 一个客户端可同时订阅全局库与多个项目库。每个监听器独立记录游标。重放未结束时先缓冲实时事件，按游标去重，缓冲区满时从已确认的游标补读。取消某个监听不能中断其他监听。显式关闭客户端后，迟到的重连结果必须失效。
- 文档、固定栏和 Run 详情保留 `homeId`。浏览器传来的 `expectedHomeId` 只能用于核对。宿主先按会话和可用范围解析，再拒绝归属不符的请求。目录、票号、Run 号和修订号都可能复用。打回时仅在 Run 所在库重开工单。
- 编辑正文时保留打开编辑器时的原文和修订。重选同一张票不能自动采用别人的新修订。提交前发生冲突时保留草稿，提示用户核对。
- 支持输入操作的宿主先等 `execute` 返回同一次认领的回执。只有原会话和工单仍在前台才调用输入框。收到 `executionRestricted` 时，详情展示限制原因，引用序列化也要中止。
- 认领会把工单置为 `in_progress`。浏览器提交前关闭详情或断线，工单可以保留此状态，适配器不会因此给会话增加运行标记或写权限。同步提交返回后，浏览器发送 `execute-confirm`，宿主复核会话、工单库、工单和修订。原客户端重试未发送的引用时复用认领，提交后的重试只补确认。临时回执只保存在内存里，有效期为 5 分钟。刷新页面、重启或回执过期后，先核对工单及会话再做决定。输入框没有模型收件回执。
- 若旧宿主同时提供 `layout.openDetails` 和 `layout.closeDetails`，保留临时接管 `details` 的路径，关闭后显示原有工具详情。

### 2.4 早期链式插槽的会话归属（TICKET-0021）

- **matched share 在选举瞬间冻结**。select 里读全局"当前会话"之类的侧信道 → 会话切换首帧读到旧值且不可更正。
- 正确做法：select 无条件认领（`select: () => ({})`），组件用**框架下发的 sessionId prop**（session 作用域标准件）做归属。

### 2.5 输入触发与 chip

- 触发字符 `'/' | '@'` 是冻结契约（`ui-input-trigger/src/types.ts` + detect.ts 硬编码），外部插件加不了 `#`；用 `ctx.inputTriggers.registerSource()` 在现有字符下注册新 source。
- **`ReferenceInsert.source` 必须等于 source 的 `name`**——提交时按 `roster.find(s => s.name === occurrence.source)` 查 codec，不匹配报 "no serializer for reference source"。
- 选票时将工单号和工单库标识放进候选的 `value`，再写入 `ReferenceInsert.ref`。引用条按完整引用缓存，剪贴板仍显示 `@工单号`。发送时核对当前会话和工单库。升级前只保存了编号的引用需要重新选择。
- `node/search` 查标题和正文。输入完整编号时，插件在同一工单库用 `node/get` 补齐精确结果，放在正文引用它的其他工单之前，保持去重和条数上限。
- chip 是 textarea 背景层的固定 4em 单元格（一个 U+FFFC 占位符）：label 必然裁切、不可点击。完整标题/点击交互用 `conversation.input.dock` 的引用条承载——dock 的 owner（InputZone）暴露 `input.occurrences` 引用占位表，删 chip/提交自动同步。
- dock 对齐公式（TodoPanel 同款）：`margin: 0 auto; width: calc(100% - 2×side-clearance - 4×dock-inset); max-width: calc(card-max-width - 4×dock-inset)`。

### 2.6 样式

- CSS Modules 需要内联插件（lightningcss transform + `<style data-plugin>` 注入），复刻自 `packages/client/tsdown.client.ts`。
- 颜色走 `--dsw-*` 语义 token；字号用 `--dsw-font-*` 族；暗色主题下 `--dsw-alias-brand-primary` 是近白色（按钮填色别用它，发送按钮用 `--dsw-alias-button-info-fill` + 白字）。
- 原生 `<select>` 的 `<option>` 里 emoji 正常显色，普通字符无法按选项着色。
- 面板拖拽用 AppFrame 模式：`setPointerCapture` + rAF 节流 + 起点基准宽度。

---

## 三、Host 插件

### 3.1 工具

- `ctx.tools.register(defineTool({...}))`；host-plane 注册落全局层，**所有会话可见**（standard preset 无 restrict 掩码）。
- 参数 DSL：可选默认、`required: true`、`enum`；output 规范值要是程序化 JSON（对象字段需 `required: true` 否则类型全可选）。
- 拿 cwd/会话：`exec.agent?.session.header.cwd` / `.id`。
- 执行中询问用户：`ctx.userQuestions.ask({ questions, agent: exec.agent, signal: exec.signal })`（无 UI 环境会抛，需回退路径）。

### 3.2 数据与存储

- sqlite 用内置 `node:sqlite`（**惰性 `await import`**，Node 22 有 ExperimentalWarning）；WAL 模式。
- **FTS5 的 unicode61 分词器不切分 CJK**（整段中文成一个 token，前缀查询失效）——中文搜索用参数化 LIKE。
- schema 迁移：`PRAGMA table_info` 探测 + `ALTER TABLE` + 版本号记 meta 表。
- 双写一致性（SQLite 索引 + Markdown 内容）：文件为内容权威、库为查询索引，frontmatter 驱动 `reindex` 自愈；文件内的受管区块用 HTML 注释标记（`<!-- omt:children -->`）。
- 多 home 场景 id 要全局唯一：pool 分配时同步各 home 计数器。

### 3.3 RPC 与推送

- 两端通过 DSH 的连接服务通信。0.2.1-rc.2 的 `rpc.handle` 在 Connection 的上下文读取 `webServer`。仅给 OMT 声明注入无法满足这个接收方的要求。使用连接服务面向所有者的 `fetch.register`，让 DSH 处理认证、请求限制和卸载。不要直接挂到无认证的 Web 路径。
- 浏览器将逻辑调用 `/omt` 封装为 `rpc.call('/api', 'omt', { endpoint, payload }, signal)`。Host 收到 `POST /api/omt`，按 DSH 的 `clientRequestSchema` 解析，再按 OMT 的端点校验参数、会话和数据归属。现有 daemon 协议不变。
- 同一权限下的 `GET /api/omt/events` 提供 SSE。断开、取消、缓冲区满或插件卸载时释放订阅。重连时重新读取当前视图，浏览器关闭详情后保留的选中标记不能重新打开详情。
- 服务和组件按实际能力注册。Web 0.2.1-rc.2 和 0.3.0-rc.4 的默认配置都缺少 `settingsScope`，因此只让提示词设置依赖这个服务。两个版本的 `conversation.chat.turnTail` 均为 list，注册时提供稳定的 `id`，组件按宿主传来的 `sessionId` 取数据。

- DSH Web 0.2 和 0.3 用 `sessions.list.byId` 里 `retainedBy.mainView > 0` 的行表示当前会话。抽屉、浮窗和文档层共用 `mainSession`，侧栏按钮无需推断当前项。跨会话清理共享的树、Run 和引用摘要。提交 `@工单` 时从当前会话读取，不能借用最近一次搜索的会话。
- 初次建库只在明确选中当前项目创建根 Epic 时创建 `<cwd>/.omt`。目录位置取自活跃会话。并发请求共用一次登记和重连。按编号直接打开工单或 Run 也要先解析工作区，以免首次读取抢在目录树之前命中同号全局项。
- 同时验证两个项目和全局库都有 `EPIC-0001` 的情况。切换项目时检查未提交的进度、正文草稿、重试和 Run 操作，断线后检查面板能关闭、重连能更新、在途读取不会使面板重开。
- 补测同一会话中新建项目库、同一路径换库和符号链接别名。保持两个库里有同号的待确认 Run，核对确认、打回和执行提醒都只影响原工单库。编辑正文期间从 CLI 追加笔记，再点固定栏重选并保存，确认旧草稿不会覆盖笔记。

- skill 内嵌：`ctx.skills.register({ name, description, content, source: 'runtime' })`；多 skill 可同时激活（用户手势逐个注入、模型按需加载）。

---

## 四、测试

- host 核心逻辑纯 vitest（node 环境，temp dir）。
- client controller 测试：`vitest.config.ts` alias 掉 platform 模块（`dsh-client-runtime/client` → 本地 mock）；涉及 DOM 的用例文件首行 `// @vitest-environment jsdom`（jsdom 要显式装）。
- e2e 需要模型时：实例要带 provider token 的环境变量（settings.yaml 只存 `apiKeyEnv` 名字）。
- [在全新 profile 验证打包插件](runtime/distribution.md#独立-web-配置试用)。登录前两条路由都应拒绝访问。登录后核对网页建票、CLI 读写、事件推送、详情编辑与关闭。开发者控制台不能出现插件加载失败或脚本异常。仅测试 Node 导入或 HTTP 状态码会漏掉浏览器服务注入和插槽错误。

## 五、协作机制（OMT 自身约定，可供参考）

- ticket 操作全走 `omt_*` 工具；接手先 `omt_show` + 置 in_progress；完成 append 结论 + 置 done。
- 归档是独立维度（archived 布尔），归档即只读（core 层强制），恢复后才能改。
- Epic 创建的归属（workspace/global）由用户弹窗决定，模型不替用户决定。
