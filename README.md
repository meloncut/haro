# Haro · 哈罗中枢（Rust + Tauri v2）

> 本地优先的纯 Rust 跨平台数字员工中枢，将即时通讯通道与本机多个 AI 执行引擎（Harness）解耦编排，支持 **macOS** 与 **Windows** 原生运行。

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#开源协议--license)

---

## 核心特性

- **多通道接入（`haro-channels`）**：内置企业微信长连接（原生流式气泡与图片收发）、Telegram Bot API 长轮询、**KOOK（开黑啦）官方 WebSocket 长连接**（私聊/频道、限频流式刷新与图文收发），以及桌面端零通道本地直聊；预留飞书与钉钉适配层。
- **核心编排与安全边界（`haro-hub`）**：一窗一总管、防抖合批、多引擎后台任务池、中断自动续跑、三层保密墙（Owner / Internal / External）、高危操作审批与自进化记忆/技能沉淀。
- **多 AI 引擎统一抽象（`haro-harness`）**：自动探测并调度本机 **Antigravity**、**Codex (ChatGPT)**、**Claude Code**，支持物理只读沙盒、自由路由与历史会话接续。
- **本地优先便携空间（Portable Vault）**：数据库（SQLite WAL + FTS5）、`MEMORY.md`、技能包、工作空间和缓存集中存放在 `~/haro`（或 `HARO_VAULT_ROOT` 指定路径），支持跨机迁移。
- **原生双端桌面体验（`haro-desktop`）**：基于 Tauri v2，支持 macOS 顶部菜单栏与 Windows 系统托盘常驻、跨平台单实例锁、零构建前端控制台与本地 MCP 桥接（`haro-mcp`）。

---

## 架构总览

```text
入口通道 (haro-channels)       企业微信 | Telegram | KOOK（WebSocket）| 桌面端本地直聊 | 飞书/钉钉预留
        │
        ▼
核心调度 (haro-hub)            一窗一总管 + 三层保密墙 + 高危审批 + 异步任务池 + 记忆/技能自进化
        │
        ▼
本地服务与 MCP (haro-server)   Axum HTTP/SSE 控制台 + haro-mcp (Unix Socket / Windows Bridge)
        │
        ▼
执行引擎 (haro-harness)        Antigravity | Codex | Claude Code（自动探测 + 自由路由）
```

## 目录结构（Cargo Workspace）

- `crates/core`（`haro-core`）：领域模型、SQLite（WAL + FTS5）、便携空间（Vault）、配置与 `MEMORY.md` / `SKILL.md` 存储
- `crates/channels`（`haro-channels`）：统一 `ChannelAdapter` Trait（企业微信、Telegram、KOOK 等通道适配）
- `crates/harness`（`haro-harness`）：统一 `Harness` Trait 与本机探测注册表（Antigravity / Codex / Claude Code）
- `crates/hub`（`haro-hub`）：`Orchestrator` 总管调度、`WorkerPool` 异步任务池、`EvolutionEngine` 与空间治理
- `crates/server`（`haro-server`）：本地 Axum HTTP/SSE 服务、`haro-mcp`（stdio JSON-RPC 2.0）与无头服务入口 `haro-server`
- `crates/desktop`（`haro-desktop`）：Tauri v2 原生桌面端（macOS 菜单栏 / Windows 托盘 + 跨平台单实例守护）
- `ui/`：零构建前端控制台（桌面 WebView 与浏览器共用）

---

## 快速开始

### 环境要求

- **Rust**：1.85+（项目使用 Rust `edition = "2024"`）
- **macOS**：Xcode Command Line Tools
- **Windows**：Visual Studio Build Tools 2022（C++ 桌面开发工具集）+ WebView2 Runtime（Windows 11 默认自带）

### 构建与运行

```bash
# 1. 运行测试
cargo test --workspace

# 2. 编译 Release 产物（桌面端 + MCP 桥接 + 无头服务）
cargo build --release --workspace

# 3. 启动桌面应用（开发模式）
cargo run -p haro-desktop

# 4. 仅启动无头本地服务（默认监听 http://127.0.0.1:8787）
cargo run -p haro-server --bin haro-server
```

macOS 打包应用包：

```bash
./scripts/package-macos.sh
```

Windows 编译产物位于 `target\release\`：
- `haro-desktop.exe`（桌面端主程序）
- `haro-mcp.exe`（供 Antigravity / Codex 调用的本地 MCP 桥接）
- `haro-server.exe`（无头本地服务端）

### 数据目录与安全

默认使用用户目录下的 `haro` 文件夹（`~/haro` 或 `%USERPROFILE%\haro`），也可通过环境变量 `HARO_VAULT_ROOT` 自定义路径。安全策略详见 [SECURITY.md](SECURITY.md)。

---

## 开源协议 / License

本项目采用 **MIT** 或 **Apache-2.0** 双重开源协议，你可以按需任选其一使用：

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) 或 <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) 或 <https://opensource.org/licenses/MIT>)
