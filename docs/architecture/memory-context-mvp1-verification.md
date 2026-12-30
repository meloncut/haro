# 一期 MVP 验收记录

任务：#313 · 落地 Haro 记忆与上下文架构一期 MVP；本轮 #315 · 修复独立审稿检出的 6 项 P1 并复验。验收日期：2026-12-30。

基线：本地 main `36503f5970ca25d7c230457a5f068dd37fd56483`。独立分支：`feat/memory-context-mvp1`，任务目录内 `haro-src` worktree。主仓库保持干净，未合并、推送、覆盖安装或重启本机 Haro；运行数据库没有被新代码打开写入。

## 自动化结果

环境：Windows x86_64，Rust 1.101.0，Node 20.11.1。实际执行：

```text
python scripts/verify_memory_context.py --output target/p1-verification-final
  cargo test --workspace
  node scripts/test_channel_registry.mjs
  node scripts/test_group_chat.mjs
  node scripts/test_memory_context.mjs
  node scripts/test_ui_helpers.mjs
  node scripts/test_ui_markdown.mjs
  cargo build --release --workspace
```

| 检查 | 结果 |
| --- | --- |
| Rust 全量测试 | 325 通过，0 失败，0 忽略，0 编译告警 |
| 前端测试 | 5 个脚本全部退出 0；记忆 UI 25 项契约通过 |
| Windows Release 全工作区编译 | 退出 0，0 编译告警 |
| 基线回归 | main 原有 296 项测试全部保留；一期 21 项及本轮新增 8 项 Rust 测试全部通过 |
| 金标 | 15/15，包含在 cargo test 中；12 条预期首位命中、3 条预期零召回 |

Rust 按组件统计：channels 51、core 94、desktop 12、harness 41、hub 82、server 43、MCP 二进制 2。本轮原始日志和机器可读统计在 `target/p1-verification-final/`，包括 `cargo-test.log`、各前端日志、`release-build.log`、`summary.json`。该目录不随源码提交，含环境路径，不作为公开产品资产。

## 本轮 6 项 P1 修复与回归

修复起点为 `16e3c84802d25aee2a7afb9f9a41b31efaf6f7a2`，沿用 `feat/memory-context-mvp1`。开始时仅有外部任务文件 `TASK.md` 未跟踪，保持原样、不加入提交。本轮没有迁移脚本变更，不触碰运行数据库。

| 问题 | 修复及证据 |
| --- | --- |
| 执行模式缺少只读 | 修正 option 开闭标签；前端断言空值、read_only、normal、auto 四项及闭标签合法性 |
| 脱敏漏报与误伤 | 环境变量前缀、snake/camelCase JSON 键、AWS/Slack/JWT、Basic 和 URL 凭据均有正例；普通英文说明有反例；额外验证说明文字包围密钥、字母密钥带后续说明，及入库/FTS 不含明文 |
| worktree 重复建项目 | 真实 Git 创建两个 worktree，验证 gitdir（含相对路径）与 commondir 归并、共享记忆；规则只取当前 checkout，并保留普通仓库/worktree 显式绑定子目录的规则边界；嵌套仓库、非 Git 目录、独立 gitdir 维持隔离 |
| 规则超限打断对话 | 超限返回 oversized、空正文且不可信；其余规则/记忆继续装配；从已信任变超限触发上下文刷新；规则面板、账本均显示超限，禁止信任 |
| 长记忆无法召回 | 保留 16384 字节正文接口上限，脱敏后再次校验；总预算对齐到 16640（正文加 256 字节包装余量）。ASCII/中文最大边界、最长 kind/i64 rev、超限及脱敏膨胀均验证；合法最大记忆可完整召回 |
| Claude 能力误判 | 只解析精确 --permission-mode 选项内声明的 choices/possible values/supported modes 列表；精确检查 plan/default/auto，拒绝其他选项、autoupdate、automatic、default 描述等误命中；只读额外要求独立 tools 与 strict-mcp-config 选项 |

先运行新增回归并观察原实现失败，再落实修复。保留旧表、旧接口和历史账本读取；新账本记录实际预算，旧账本缺少预算字段时仍显示历史 1200。预算提高的代价是单轮最大记忆注入量增加到约 16KB，未截断已采纳原文，相关度门槛与 8 条上限不变。

本轮 UI 额外以实际 `memory-context.js` 处理器和轻量 DOM 执行规则面板/账本渲染测试，不启动已安装应用。下述旧库副本迁移与浏览器预览是一期原验收记录，本轮未重新读取生产库或重做截图；迁移原子性、幂等、项目/候选隔离及 15 条金标均随本轮全量 Rust 测试重跑。当前机器未发现 Claude CLI，本轮用正反例帮助文本验证解析，不声称已完成 Claude 实机运行。

## 五类红线与补充边界

| 红线 | 验收证据 |
| --- | --- |
| 跨项目隔离 | A/B 项目数据混合时，只召回指定 project_id；真实 hub 请求装配对非主人会话不注入私有项目上下文 |
| 候选隔离 | candidate/rejected 不进入 SQL/FTS 打分池；MCP/REST 提案固定 candidate，伪造 status 被拒绝；后台租约不能冒用别的任务 |
| 规则变更 | USER_RULES/AGENTS 改动、删除、撤信任触发前缀刷新/重信任；子目录新增规则增量追加；原生读取引擎不重复注入 AGENTS 正文 |
| 零召回 | 中英金标覆盖相关查询和闲聊/继续；短查询仅精确匹配；会话去重、8 条及 16640 字节保守上限受测试约束 |
| 脱敏、迁移、模式 | 密钥在记忆/FTS/检查点入库前脱敏；旧表与原字段保留；迁移失败事务撤销、重复打开幂等、未来版本拒绝；不支持的引擎模式显式失败 |

另外覆盖：人工采纳修订冲突、事务替代、账本禁止更新/删除、桌面 token 与引擎 token 隔离、只读账本 HTTP 方法、规则确认哈希竞争、引擎恢复旧会话失败后重建完整上下文、旧活跃记忆被替代后重建会话，以及 USER_RULES 按 UTF-8 字节限制 2KB。

## 15 条金标回放

| 查询 | 预期/实际 |
| --- | --- |
| `src/cache.rs` | 缓存契约 / 命中 |
| `invalidate_cache` | 缓存契约 / 命中 |
| `缓存失效` | 缓存契约 / 命中 |
| `请检查 E1042` | 会话错误 / 命中 |
| `会话过期` | 会话错误 / 命中 |
| `expired session lease` | 会话错误 / 纯全文命中 |
| `SSE` | 网关约定 / 命中 |
| `网关流式` | 网关约定 / 命中 |
| `proxy_buffering` | 网关约定 / 命中 |
| `数据库迁移` | 迁移约定 / 命中 |
| `必须保持旧数据` | 迁移约定 / 纯全文命中 |
| `数据库` | 迁移约定 / 命中 |
| `你好谢谢` | 0 条 / 0 条 |
| `继续` | 0 条 / 0 条 |
| `What is the weather tomorrow?` | 0 条 / 0 条 |

这是固定小样本的正确性结果，不代表开放输入的零错误保证。

## 真实旧库的隔离副本迁移

通过 SQLite 只读连接和 backup API 制作一致副本，只对任务目录 `migration-test-copy.db` 执行 `verify_context_upgrade` 示例，并第二次打开验证幂等。副本迁移后原有列逐行摘要与迁移前一致：tasks 186、messages 2451、chat_sessions 4、bot_session_bindings 2、settings 164、contacts 3、approvals 0、skill_candidates 24、task_subscriptions 186、pending_completions 0、completion_deliveries 39。

`integrity_check = ok`；`foreign_key_check` 0 条；迁移版本为 1。比较记录在任务目录 `migration-copy-comparison.txt`。副本含本机业务数据，只留任务目录，不加入 Git、不随截图发送。

## UI 与引擎验收范围

浏览器加载实际 `ui/index.html` 中的新增区域、`memory-context.js/css`，使用独立样例 API。已实际操作：全部候选默认未勾选；选择一条再采纳只处理该条；完成后选择清空、批量按钮禁用；来源/脱敏原文正常显示；展开规则原文与完整哈希；透视镜显示入选/排除理由。截图为任务目录 `memory-context-preview.jpg`。这验证的是独立预览交互，未声称已经安装后的桌面端生产冒烟。

Codex 0.180.0 的本机 `--help`、`exec --help`、`exec resume --help` 已核查；新建及恢复模式参数有测试。该机未安装 Claude Code，验证采用参数契约测试和官方 CLI 文档，运行时还会核对本机能力，不支持则报错。当前 Antigravity RPC 无可核验的模式协议，因此显式三种模式均拒绝，保留未指定模式的原有行为。没有启动真实引擎执行生产任务来模拟模式成功。

AGENTS 信任是授权记录和内容变化检测，不保证防投毒，也不阻止原生引擎自行读取。子目录增量规则在使用新 cwd 的下一次上下文装配时发现，不监控外部 CLI 内部 chdir。

## 审核入口

- 架构、接口、范围及后续上线操作与验收清单：`memory-context-mvp1.md`。
- 数据/迁移/检索/规则：`crates/core/src/context/`。
- 实际会话接线：`crates/hub/src/context.rs`、`orchestrator.rs`、`worker_pool.rs`。
- 模式映射：`crates/harness/src/execution_mode.rs` 及三引擎适配器。
- API 与权限：`crates/server/src/context.rs`、`context/tests.rs`、`crates/core/src/mcp_schema.rs`。
- 桌面界面：`ui/index.html`、`ui/memory-context.js`、`ui/memory-context.css`。

本次提交供审核；合并、安装、重启和推送不在本轮执行范围。独立审稿及安装后实机渠道冒烟留待后续批准的安装流程。
