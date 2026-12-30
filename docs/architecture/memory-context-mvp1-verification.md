# 一期 MVP 验收记录

任务：#313 · 落地 Haro 记忆与上下文架构一期 MVP。验收日期：2026-12-30。

基线：本地 main `36503f5970ca25d7c230457a5f068dd37fd56483`。独立分支：`feat/memory-context-mvp1`，任务目录内 `haro-src` worktree。主仓库保持干净，未合并、推送、覆盖安装或重启本机 Haro；运行数据库没有被新代码打开写入。

## 自动化结果

环境：Windows x86_64，Rust 1.101.0，Node 20.11.1。实际执行：

```text
python scripts/verify_memory_context.py --output ../verification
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
| Rust 全量测试 | 317 通过，0 失败，0 忽略，0 编译告警 |
| 前端测试 | 5 个脚本全部退出 0；新增记忆 UI 15 项契约通过 |
| Windows Release 全工作区编译 | 退出 0，0 编译告警 |
| 基线回归 | 原有 296 项测试全部保留并通过；新增 21 项 Rust 测试 |
| 金标 | 15/15，包含在 cargo test 中；12 条预期首位命中、3 条预期零召回 |

Rust 按组件统计：channels 51、core 87、desktop 12、harness 40、hub 82、server 43、MCP 二进制 2。原始日志和机器可读统计在任务目录 `verification/`，包括 `cargo-test.log`、各前端日志、`release-build.log`、`summary.json`。该目录不随源码提交，含环境路径，不作为公开产品资产。

## 五类红线与补充边界

| 红线 | 验收证据 |
| --- | --- |
| 跨项目隔离 | A/B 项目数据混合时，只召回指定 project_id；真实 hub 请求装配对非主人会话不注入私有项目上下文 |
| 候选隔离 | candidate/rejected 不进入 SQL/FTS 打分池；MCP/REST 提案固定 candidate，伪造 status 被拒绝；后台租约不能冒用别的任务 |
| 规则变更 | USER_RULES/AGENTS 改动、删除、撤信任触发前缀刷新/重信任；子目录新增规则增量追加；原生读取引擎不重复注入 AGENTS 正文 |
| 零召回 | 中英金标覆盖相关查询和闲聊/继续；短查询仅精确匹配；会话去重、8 条及 1200 token 保守上限受测试约束 |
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
