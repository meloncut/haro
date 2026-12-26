# Security Policy

## Local-First Data & Credentials

Haro stores runtime state, conversation history, and channel credentials (such as WeCom / Telegram bot secrets) locally in your portable vault directory (default `~/haro` or `%USERPROFILE%\haro`, overridable via `HARO_VAULT_ROOT`):

- **Never commit or publicly share** `data/state.db`, `data/config.json`, `credentials/`, `cache/haro-mcp-win.json`, or `*.sock` files.
- On Unix/macOS, Haro restricts local MCP Unix sockets (`haro-mcp.sock`) and sensitive credential files to owner-only permissions (`0600` / `0700`).
- On Windows, Haro writes a per-boot random bridge secret (`cache/haro-mcp-win.json`) paired with per-turn `turn_token` session leases so local MCP tools remain scoped to active authorized turns.

## Reporting a Vulnerability

If you discover a security vulnerability in Haro, please **do not** open a public issue with exploit details. Instead, use GitHub's **Private Vulnerability Reporting** (Security Advisories) on this repository, or contact the maintainers privately with reproduction steps and impact assessment.
