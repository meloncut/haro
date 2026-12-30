# Haro 记忆与上下文架构 · 一期 MVP

基线：本地 main `36503f5970ca25d7c230457a5f068dd37fd56483`。一期只管理记忆、规则信任、项目归属与上下文，不实现 Shell、文件或外连拦截，也不实现外部副作用对账。主仓库与本机运行实例不在本次修改范围内。

## 数据与职责

```mermaid
flowchart LR
    U[人写 USER_RULES / AGENTS] --> H[逐轮 SHA-256 核对]
    H --> T[桌面查看原文并确认信任]
    T --> P[冻结前缀 / 规则变化重建]
    C[cwd] --> R[项目与仓库归属]
    R --> S[项目内 active 记忆检索]
    A[明确记录或纠偏] --> M[MCP / REST 提案]
    M --> D[脱敏后 candidate]
    D --> V[桌面人工审阅 / 修订号核验]
    V --> S
    K[任务检查点] --> B[上下文装配]
    P --> B
    S --> B
    B --> E[原生引擎]
    E --> L[只追加上下文账本]
    L --> I[只读上下文透视镜]
```

| 数据 | 所属模块 | 边界 |
| --- | --- | --- |
| `projects`、`project_repos` | core/context/storage | 项目可先无仓库，再挂多个目录；目录唯一归属 |
| `tasks.project_id/checkpoint_json/rev/execution_mode` | 原 tasks 表追加字段 | 原字段、默认任务行为与旧 API 保留 |
| `memory_items`、`memory_fts` | core/context | 所有提案固定 candidate；不存在全局软记忆作用域 |
| `trusted_rule_files` | core/context/rules | 只保存人确认的路径、完整哈希、确认时间 |
| `context_sessions` | core/context/rules | 冻结前缀、规则清单、去重状态与轮号；不保存授权凭证 |
| `context_ledger` | core/context/rules | SQLite 触发器拒绝 UPDATE/DELETE；只追加已完成引擎回合 |
| `context_schema_versions` | core/context/mod | 从 1 开始连续递增，拒绝未来版本和断号 |

`projects`、`project_repos`、`tasks`、`memory_items` 带默认 1 的 `rev`。现有 Task DTO 不新增必填项，扩展字段通过 TaskContext 接口读取。检查点写入及审阅要求客户端传回当前修订号；不匹配返回 409。重复绑定同一项目不增加修订号。

## 迁移与打开目录

旧初始化和已有 catalog 迁移保持不变。新迁移在其后执行，使用独立的顺序 SQL 文件和 `BEGIN IMMEDIATE` 事务，DDL 与版本登记一起提交。中途错误会自动撤销未提交事务，下次启动从已提交版本继续；不提供降级 SQL 或数据库回滚接口。启动初期先检查未来版本，避免旧程序继续修改新库。

归属使用真实绝对路径、路径组件匹配、最长已绑定目录优先。无匹配时，取最近 `.git` 根目录；普通文件夹以当前目录建默认项目。嵌套 Git 仓库单独归属；两个名字相似的兄弟目录不会因字符串前缀混为一谈。Windows 路径归一化大小写。Git worktree 解析 `.git` 文件中的 `gitdir:` 和对应 `commondir`，归并到主仓库的同一项目；项目记忆共享，规则文件仍只扫描当前 worktree。无 `commondir` 的子模块及独立 Git 目录保持原归属。

## 硬规则与冻结前缀

新会话顺序为：系统角色提示 → USER_RULES → 项目卡片 → 已信任 AGENTS。任务正文、本轮指令、软记忆与检查点放在动态部分。本轮凭证只留在现有运行时凭证链，不进冻结前缀和账本。

- `USER_RULES.md` 仅从数据目录读取，按 UTF-8 字节计不超过 2048；超限时返回 `oversized` 状态并跳过正文，其余上下文继续装配。规则面板与透视镜显示上限和跳过原因，超限文件不能确认信任。无权限或格式错误仍明确报错。Haro 没有写该文件的 AI 或 REST 接口。
- 不存在 USER_RULES 时沿用经过原有权限分层的 MEMORY.md，保留现有记忆编辑与旧工具。USER_RULES 存在时新上下文不再重复注入旧 MEMORY 正文。
- 合规大小的 USER_RULES 和 AGENTS 均按完整原始字节计算 SHA-256；首次或改动后，需要桌面确认对应原文。未信任正文不由 Haro 注入。UI 展示的敏感值被遮盖，确认仍绑定完整文件哈希，并在提交时重新读文件比较。超限文件只读取上限加 1 字节，不返回正文或伪造完整哈希。
- AGENTS 只查当前 checkout 内的绑定根到 cwd 之间的祖先链（显式绑定子目录时保留子目录边界，非 Git 目录使用绑定根）；不递归扫描整个仓库，不接受逃出该根的符号链接。单个 AGENTS 上限 64KB，超限时同样跳过并记录。已信任规则变为超限会刷新旧上下文，避免继续复用旧正文。
- 相同规则清单直接复用已保存前缀。已有规则变化、删除、撤信任、项目变化、已注入记忆被替代时，重建引擎上下文；新增子目录规则作为增量消息。新上下文的完整回退提示包含当前前缀和检查点。
- 升级前的旧会话如果没有规则文件，保留原引擎会话并追加旧记忆同步；首次遇到规则文件则丢弃未知旧规则上下文。这样保留既有续跑与一次性审批任务的语义。
- Codex / Antigravity 的 AGENTS 正文由引擎原生读取；Haro 只校验、提示待信任并入账，不重复注入。**信任只记录授权，不承诺防投毒，也不能约束原生引擎自行读取未信任文件。**

## 软记忆检索

数据库候选查询和 FTS 查询都硬编码 `project_id = ? AND status = 'active'`。candidate / rejected 连打分池都不进入，不在透视镜展示为可注入候选。

1. 精确标签、路径、符号与错误码加权；FTS5 trigram 负责英文和中文正文召回。只将经引用转义的词项传给 MATCH。
2. ≤2 字符查询跳过 FTS，只做精确标签或实体匹配。常见寒暄/继续类词跳过全文查询。
3. 标签命中 +6，路径/符号/错误码命中 +6，FTS 基于覆盖率贡献 1～4 分并加入上限 0.1 的 BM25 调整，门槛 3。
4. 允许 0 条；最多 8 条，软记忆正文连包装一起计入预算。为兼容不同引擎分词，按 UTF-8 字节作保守 token 上界。保留单条正文 16384 字节的既有接口上限（脱敏后也检查）；每轮合计上限调整为 16640，给单条最大正文留出 256 字节来源标记余量，保证合法记忆不会因自身大小永远被预算排除。完整注入，不截断正文。代价是最坏单轮注入上限高于原先 1200 字节；相关度门槛、条数上限和去重规则不变。
5. 同一实际上下文按 `id:rev` 去重。被替代的记忆会令旧上下文失效，避免旧指令残留。检查点单独注入，不占 8 条/16640 配额。新账本记录实际预算，旧账本仍按历史 1200 上限展示。

一期记忆为主人私有数据。主人私聊和 owner_only 任务接入该链路；内部及外部窗口、群聊维持原有权限分层，不因共用 cwd 而读到主人软记忆。项目归属不从消息正文猜测。

## 写入与人工审阅

提案 DTO 不含 status/global 字段，并拒绝未知字段；INSERT 固定 `'candidate'`。MCP 名称为 `haro_propose_memory`，旧前缀兼容别名 `wecom_propose_memory` 走同一路由。仓库实际没有 crates/mcp，schema 仍放 core/mcp_schema，stdio 桥和 HTTP 路由沿用 server。

MCP 通过本轮租约核权，从真实任务的 workspace 推导项目，而非相信 AI 自报项目。后台租约额外绑定任务 ID；普通发图租约不能提案，当前任务不能冒用另一任务。主人总管只可对主人可见任务提案。该工具不自动遍历历史会话、不自动提炼。

正文和标签在 INSERT/FTS 索引前脱敏。检查点递归脱敏字符串和 api_key/token/secret/password/private_key 等字段，避免破坏 JSON 结构。覆盖 sk-/ghp_/github_pat_、Bearer、赋值、私钥块、本轮租约串；这是基础规则脱敏，不能识别所有自定义或编码后的秘密。

桌面审阅展示来源任务标题、原文、证据哈希与被替代原记忆，默认全不选；单条采纳/丢弃和“处理已选”均可用。采纳替代必须同时提交旧条目的修订号，在一个事务内将旧 active 设为 rejected、新 candidate 设为 active；任何一方漂移则全部失败。桌面 token 与引擎 token 分离，MCP 没有采纳、改规则或信任接口。

## 只读账本与恢复

账本记录项目、轮号、规则哈希、各文件信任状态、每条 active 记忆分数/排除原因、已注入正文快照、预算和检查点大小。完成引擎回合后，账本与新去重状态在同一事务提交。失败调用不消耗去重状态；它可能已经被引擎读取的内容不在此假称“未执行”，重复上下文不代表重复业务授权。

UI 与 `GET /api/context/ledger` 直接读账本，支持会话/任务筛选及游标。无修改账本 API。持久化冻结状态用于连续上下文，绝不恢复授权；既有凭证租约仍只存在于运行时。

## 原生执行模式

只在已有 harness 参数层扩展显式 `read_only / normal / auto`；不接管原生 Shell、文件、网络或审批。

- Codex：read_only 使用原生 read-only 沙箱与 never；normal 使用 workspace-write 与 on-request；auto 使用 workspace-write、on-request 和原生 auto-review reviewer。新建/续跑均携带参数，auto 会分别验证 exec 与 resume 的帮助输出。不会将显式请求替换成 bypass。
- Claude Code：分别映射 plan（仅 Read/Glob/Grep，严格 MCP 配置）、default、auto。启动前核对本机 CLI 帮助是否声明所需参数，不支持就报错。plan 配合工具列表是引擎原生限制，不宣称构成 OS 沙箱。
- Antigravity：当前适配器使用常驻会话/RPC，未找到可验证的这三种模式协议；任何显式模式均报“不支持”，不伪造模式成功。
- 未指定模式的旧调用保持原行为，避免升级悄悄改变既有任务权限。可在任务停止后通过桌面/REST 设置下一次续跑模式；read-only 历史任务不能借 mode 升权。

本机核查依据：Codex CLI 0.180.0 的 `--help`、`exec --help`、`exec resume --help`。Claude 参数参考[官方 CLI 文档](https://code.claude.com/docs/en/cli-reference)，该机器未安装 Claude CLI，因此使用参数契约测试验证，并在实际启动时强制能力核验。Antigravity 根据仓库现有适配器实现核查。

## 接口清单

所有 `/api/context/*` 接口均使用现有桌面授权中间件；不以 localhost 或 CORS 代替 token 校验。

| 接口 | 用途 |
| --- | --- |
| GET/POST `/api/context/projects` | 列项目 / 新建零仓库项目 |
| POST `/api/context/resolve` | 打开目录并自动归属 |
| GET/POST `/api/context/repos` | 列仓库 / 追加仓库绑定 |
| GET `/api/context/memories` | 项目内按状态列记忆及来源标题 |
| POST `/api/context/propose` | 桌面提交 candidate |
| POST `/api/context/review` | 桌面按 rev 采纳/丢弃 |
| GET `/api/context/rules` | 当前目录规则原文与哈希 |
| POST `/api/context/trust`、`revoke` | 确认当前哈希 / 撤销信任 |
| GET `/api/context/ledger` | 只读账本，最多 100 条/页 |
| GET/POST `/api/context/checkpoint` | 任务扩展状态 / 脱敏检查点 |
| POST `/api/context/execution-mode` | 为已停止任务设置显式模式 |
| POST `/api/hub/propose-memory` | 通过本轮租约提交任务项目 candidate |

## 验收

`cargo test --workspace` 包含五类红线、15 条中英金标回放、HTTP 权限/修订冲突测试、真实 harness 请求装配测试及各引擎参数契约。前端新增 Node 合约测试覆盖默认不选、选择集合、替代版本、账本解析与原文不作为 HTML 渲染；原有前端脚本全部保留。UI 浏览器交互使用独立验收数据，不连接运行中的 Haro。

15 条金标包含路径、符号、错误码、中文标签、英文纯全文、中文纯全文及 3 条无关/闲聊查询；通过不等于承诺任意输入“零错误”。最终命令、数量和产物见同目录验收报告。

## 审核后的上线操作与验收清单（本次不执行）

1. 上线前：复核完整提交和主分支差异、独立审稿与测试结果；确认备份应用、数据库/WAL 的一致快照；确认 USER_RULES 的 2KB 限制及新规则需要人工信任。旧 MEMORY 无需搬迁。
2. 安装：遵循主人现行 Haro 专用安装流程，展示合并清单并取得该次授权后才安装。此分支未更新 main、不推送、不重启。接口仅沿用本地桌面服务，不新增网关；若既有代理承载 SSE，仍核验防缓冲和超时。
3. 客户端：桌面包需包含 memory-context.js/css；首次打开记忆页，选择/打开项目目录，核对规则原文并逐项信任；旧 AI 工具缓存需按既有工具签名机制刷新。
4. 安装后五分钟：实机收发一条渠道消息、续跑旧任务、提交候选并确认默认未选、采纳后相关查询命中、切换项目不串记忆、改 AGENTS 后重信任、查看账本，核对本机应用/main/任务提交及渠道状态。
5. 异常兜底：先停止新增任务并保全日志。迁移仅前向；不得用降级程序直接打开未来版本库。恢复旧应用及一致数据库备份属于单独回滚操作，必须按主人的回滚授权规则执行，不能自动回滚业务数据。
