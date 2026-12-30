# Haro 命名兼容与扩展接口

## 兼容契约

- MCP 对外只发布 15 个 `haro_*` 工具，`endpoint_for` 同时接受旧 `wecom_*` 名称，HTTP 路由与鉴权不变。
- `haro-hub` 是客户端配置主名。Antigravity 能读取、刷新旧 `wecom-hub` 服务；Codex 每回合注册新服务并完整禁用旧表，避免重复挂载。
- `core::hub_env` 优先读取 `HARO_HUB_*`，回退旧环境变量；SOCKET 也兼容 MCP_SOCK。子进程凭证清理覆盖两个命名空间。
- 全新默认主机器人使用 `bot-haro-main`；已有配置和旧库历史继续使用原 ID。旧 schema 回填没有配置时明确归属旧 ID，不改写已有非空 ID。
- 旧目录、旧二进制发现、旧历史检索词属于显式兼容，不能机械删除。
- `scripts/migrate_haro_mcp.py --home <目录> --mcp-bin <可执行文件>` 只预览现有客户端配置；批准安装后再加 `--apply`。需要 Python 3.11+。先解析全部文件，保留无关配置，去除重复旧服务，保留禁用状态；不支持的 TOML 写法拒绝修改。安装流程应先热备所有配置。本研发任务未运行真实配置迁移。

## 模块边界

- server/lib.rs：AppState 组装、HTTP/MCP 路由与鉴权层、SSE、监听器生命周期。
- server/bots.rs、settings.rs、contacts.rs：机器人/渠道管理、配置与偏好、通讯录操作。
- server/messages.rs、media.rs、snapshot.rs：会话与消息查询、受控媒体访问、状态读模型。
- server/tasks.rs、desktop.rs、knowledge.rs、mcp.rs：任务看板、本机文件夹交互、知识与审批、MCP 请求适配。
- core/config/profile.rs：机器人权限、渠道归属与模型路由；workspaces.rs：工作空间解析与历史目录兼容。公开数据类型仍从原 config 模块导出。
- hub/lib.rs 保留公共导出与项目定位；原有集成测试放到 tests.rs。此项属于测试组织调整，不把行数下降包装成运行架构改善。

子路由只导入具体需要的共享状态和相邻 helper。API URL、序列化字段、SSE 事件、数据库表结构和依赖清单保持原契约。

## 新增一个渠道

1. 在 core/model.rs 的稳定序列化枚举声明新 wire kind；在 core/channel_descriptor.rs 注册元信息、凭据规则、会话前缀、应用 ID 脱敏策略及连接失败保留策略。
2. 在 channels/<渠道>.rs 实现 ChannelAdapter 与协议解析、发送、附件、历史能力；在 channels/lib.rs 声明模块。
3. 在 channels/registry.rs 注册连接工厂和连接验证函数。ChannelManager 按注册项创建实例，不再为启动流程添加 match 分支。企微失败移除与其他渠道保留离线实例的既有差异保留。
4. 在 ui/channel-registry.js 登记展示、配置引导、别名和目标前缀/校验信息。菜单、支持状态、会话标签及目标规范化读取该模块，无打包依赖。
5. 新协议存在特殊配置字段、权限语义、历史查询或媒体格式时，仍须在对应业务模块增加显式适配及测试；需要新 HTTP 契约时在 bots.rs 与路由根模块声明。不能仅注册空壳就宣称全套渠道能力完成。

目前状态面板仍保留各协议的状态文案，企微通讯录与跨群授权也保留专用逻辑。固定扩展点减少通用流程改动，不是动态插件系统。

## 新增一个引擎

1. 在 core/model.rs 声明持久化 HarnessKind、显示名及解析别名。
2. 在 harness/<引擎>.rs 实现 Harness：probe/probe_fast、run_turn、取消与按需实现的归档/无会话门卫接口。明确 capabilities 与 available_locally；默认能力为关闭，未实现的能力拒绝调用。
3. 在 HarnessRegistry::with_defaults 注册实现。探测与只读候选遍历已注册引擎，替换注册会清空探测缓存；归档准入按能力声明判断。
4. 补齐 UI 引擎名称及该协议需要的模型/会话/归档适配与测试。新 API Key 引擎仍须实现凭据存储和脱敏，不能复用本地 CLI 的凭据假设。

静态 wire enum 是持久化契约，仍需显式扩展；本次未引入动态加载或新的外部 crate。

## 验证

完整 Rust workspace 测试、原生 JS 语法与 scripts/test_*.mjs、Python 脚本测试、Release workspace 编译。原 POSIX 运维脚本在 WSL/Linux 测试；MCP 迁移脚本可在 Windows 测试。真实渠道账号收发、桌面安装及平滑重启留给批准安装后的实机验收。
