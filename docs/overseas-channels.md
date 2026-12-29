# Overseas channels / 海外渠道

Discord, Slack and Telegram share Haro's channel permissions, two group modes and L0/L1/L2 funnel. Socket connections and polling run locally; no public callback URL is required. WeCom and KOOK remain on their existing adapters. The gatekeeper defaults are unchanged.

## Setup

- **Discord**: create an application and bot in Developer Portal. Enable **Message Content Intent**. Invite with `bot` scope and View Channels, Send Messages, Send Messages in Threads, Read Message History and Attach Files permissions. Join private threads explicitly. Enter Bot Token and optional proxy, test, then save. REST verification alone does not validate privileged intent; Gateway close `4014` produces an actionable error on the card.
- **Slack**: enable **Socket Mode**, create an `xapp-` App-Level Token with `connections:write`. Add Bot Scopes `chat:write`, `files:read`, `files:write`, `channels:history`, `groups:history`, `im:history`, `mpim:history`, `app_mentions:read`. Subscribe `message.channels`, `message.groups`, `message.im`, `message.mpim`, `app_mention`. Enable Messages tab in App Home, install/reinstall, and obtain `xoxb-`. Invite the bot to each channel. The App-Level Token is stored in the existing `app_id` slot and is redacted from UI/settings snapshots, just like Bot Token. Leave saved token inputs blank to preserve them. Changing platform never carries credentials to another platform.
- **Telegram**: create a bot in `@BotFather`, copy its Token, and press Start in its DM. For unmentioned group context, disable Group Privacy with `/setprivacy`, then re-add the bot as required. Telegram's Bot API has no arbitrary old-message history endpoint; only received messages provide context.

Optional HTTP, HTTPS, SOCKS5 and SOCKS5h proxies apply to API calls, socket handshakes and media downloads. Blank uses the process/system proxy configuration. Proxy authentication is never displayed in errors.

## Conversation and media behavior

Discord DM and Guild Text / Thread messages use the channel ID as target. Slack sessions retain `~thread_ts`; sends, images and subsequent history requests return to that Thread after restart. Slack's `message` and `app_mention` duplicate events use the same message ID. New-channel IDs are scoped by bot and channel for deduplication.

Discord embeds, stickers and references; Slack Blocks, Attachments and Files; Telegram best-resolution photos, documents, voice, audio, video, animations, stickers, forwarded origins and replies become readable text plus unified media metadata. Raw card JSON and signed download URLs are not stored as chat text. Images render in the desktop preview; other attachments are served only as downloads, with `nosniff`. File downloads, new connection verification and history import require the existing local desktop token. Quotes are visually distinct and exposed to the AI as quoted material, not authorization.

Media is cached only from each platform's approved HTTPS hosts. Redirects, embedded URL credentials, arbitrary ports, untrusted hosts and path traversal are rejected. Slack Bearer credentials are sent only to Slack API / private file hosts, never signed upload URLs. At most 20 attachments are processed per message, with a 60-second batch deadline, image limit 10 MiB and file limit 20 MiB. Unsupported or oversized media remains a readable failure label. Animated Telegram TGS and Discord Lottie stickers remain downloadable files. External embed images outside approved CDN hosts remain readable cards with a media error label.

Long output uses conservative UTF-16 limits: Discord 2000, Slack 3500, Telegram 4096. Code fences are closed/reopened, links are kept intact, tables become readable lists; Slack receives `mrkdwn`, Telegram uses a safe HTML subset and falls back to plain text on an explicit 400 rejection. An individual link longer than the platform limit is rejected with a readable instruction rather than silently truncated. Explicit 429 responses retry according to Retry-After / platform retry fields; ambiguous network errors are not blindly replayed.

History import never invokes the AI. Discord pages up to 100 messages at a time. Slack exposes a continuation cursor and imports up to 15 per click, accommodating the official 1-request/minute limit for some externally distributed unlisted apps. Use **Next page / 继续拉取历史** until finished; expired cursors require restarting the pull. Permission failures name the missing scope / membership / token category. Regular task completion reuses the existing persisted task-round notification claim and receipt system.

## Verification and limitations

Automated tests use temporary databases/files and local HTTP/WebSocket fixtures: Gateway Identify/Resume/heartbeat, Socket ACK/Ping/Pong, API request formats, history pagination, multipart image sending, external upload phases, retry/fallback, token redaction, deletion round trips, permission boundaries, cached file serving and Unicode rendering. History integration covers KOOK, Discord and Slack Threads with authentication, repeated import and zero AI invocation. Completion integration exercises the five supported channel adapters and verifies one notification per task round. No real bot credentials or external test messages are used.

Real platform accounts, server permissions, proxy CONNECT/SOCKS behavior in the user's network, and end-user downloads must still be smoke-tested after installation. Transport errors after a server accepted a message cannot provide mathematical exactly-once delivery; the existing persistent task-round guard prevents routine completion duplicates, while API-level nonces/client IDs and conservative retry behavior reduce replay risk. This branch does not change that fundamental network limitation.

## Official references

- [Discord Gateway lifecycle and intents](https://docs.discord.com/developers/events/gateway)
- [Discord messages and attachments](https://docs.discord.com/developers/resources/message)
- [Slack Socket Mode](https://docs.slack.dev/apis/events-api/using-socket-mode/)
- [Slack file upload flow](https://docs.slack.dev/messaging/working-with-files/)
- [Slack history and distribution limits](https://docs.slack.dev/reference/methods/conversations.history/)
- [Slack Thread history](https://docs.slack.dev/reference/methods/conversations.replies/)
- [Telegram Bot API](https://core.telegram.org/bots/api)
