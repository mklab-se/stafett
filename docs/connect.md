# Connecting your harnesses to Stafett

Stafett is one MCP server that every AI assistant you use connects to. The hosted server lives at
`https://stafett.mklab.se/mcp` (your own deployment: see
[`deploy/azure/README.md`](../deploy/azure/README.md)). Every client discovers the OAuth endpoints
on its own, registers itself, and sends you to Microsoft sign-in the first time. Only addresses on
the server's allowlist get in, and each signed-in person only ever sees their own memories.

## Claude.ai, Claude Cowork, Claude mobile

Settings, **Connectors**, **Add custom connector**, URL `https://stafett.mklab.se/mcp`. Sign in when
asked. Nothing else to configure.

## Claude Code

```bash
claude mcp add --transport http stafett https://stafett.mklab.se/mcp
```

A browser opens for the Microsoft sign-in the first time a tool needs it. To have Claude Code check
in at the start of every session without being told, add `stafett skill` output as a skill
(`stafett skill > ~/.claude/skills/stafett/SKILL.md`).

## ChatGPT (and Dot, Codex)

ChatGPT: `chatgpt.com/plugins`, **+**, **Create MCP App**, the same URL as a public endpoint.
Codex CLI:

```bash
codex mcp add stafett --url https://stafett.mklab.se/mcp
```

## Gemini

Gemini CLI, in `~/.gemini/settings.json`:

```json
{ "mcpServers": { "stafett": { "httpUrl": "https://stafett.mklab.se/mcp" } } }
```

## Microsoft 365 Copilot

Copilot reaches an MCP server through an agent (needs a Microsoft 365 Copilot license): Copilot
Studio, *Tools*, *Add a tool*, *Model Context Protocol*, the same URL, authentication **OAuth 2.0**
with type **Dynamic discovery**, then publish the agent to the *Teams and Microsoft 365 Copilot*
channel. Or a declarative agent from the Microsoft 365 Agents Toolkit, with **OAuth (with dynamic
registration)**.

## GitHub Copilot (VS Code)

`.vscode/mcp.json` or the user `mcp.json`:

```json
{ "servers": { "stafett": { "type": "http", "url": "https://stafett.mklab.se/mcp" } } }
```

## Make the harness use it

Stafett's server instructions tell every client to `checkin` at the start of a conversation and to
`remember` what another assistant should know. Clients follow server instructions to different
degrees, so one line in the harness's own instructions (`CLAUDE.md`, `AGENTS.md`, a ChatGPT
project, Copilot agent instructions) makes it reliable:

> At the start of every conversation, call Stafett's `checkin`. Share agreements, preferences,
> hand-offs and reminders that other assistants should know with `remember`, and tell me in one
> line what you shared.

Stafett never replaces the harness's own memory: each assistant keeps remembering what it
remembers. Stafett carries only what should cross over.

## Local, without the hosted server

`stafett mcp serve` serves the same tools over stdio on a local memory folder
(`~/.local/share/stafett/memories`), for clients on the same computer:

```bash
claude mcp add stafett -- stafett mcp serve
```
