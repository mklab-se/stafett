# Stafett design

Date: 2026-12-08. Status: approved in conversation with Kristofer, built as 0.1.0.

## Intent

Kristofer works across many AI harnesses: Claude (Code, Cowork, claude.ai), ChatGPT (Dot, Codex),
Gemini, Microsoft Copilot and GitHub Copilot. What one harness learns or agrees on stays inside it.
Stafett (Swedish for relay race) is a shared memory those harnesses use to hand work and memories to
each other: agree on how bookkeeping is reported in Cowork, and ChatGPT reports the same way; read
mail with Dot in the morning, and Copilot on the laptop knows and can offer to continue.

## Goals

- One hosted MCP server, like pidge's, that every harness connects to with OAuth.
- Memories that stay coherent and easy to read, plus a log of who did what (harness, time, intent).
- Stafett curates: it merges near-duplicates (newest wins on conflict), and is not afraid to
  restructure everything when the structure no longer fits.
- Three kinds of memory: lasting, fading, and reminders (date-bound or situation-bound) that are
  surfaced even when the harness did not ask.
- Calls carry the harness's intent, as in pidge. A recall can be nothing but intent.
- Full documents (a lease contract) can be stored when a harness judges it important or the user
  forces it.

## Non-goals and anti-goals

- **Not a replacement** for a harness's own memory, skills or instructions. Harnesses keep their
  memory; Stafett only carries what is worth another harness knowing. It never installs skills.
- Not a file store (OneDrive is). Documents are kept only as detail memories that help continue work.
- Pushing unrelated memories into a conversation is a failure, even if technically "recall works".
  Returning nothing is a valid answer.
- No user can ever reach another user's memories.

## Decisions (made with Kristofer)

- **Sharing:** the harness decides what is worth sharing, and tells the user in one line each time
  ("Shared with Stafett: ..."). If the user says "don't", the harness takes it back (`forget`).
- **Check-in:** a harness makes one short `checkin` call at the start of each conversation, and every
  answer carries due reminders on top.
- **Skill format, not a skill engine:** each memory is a Markdown file with SKILL.md-style frontmatter
  (`name`, `description` as the "use when" routing key, plus Stafett fields). Used internally only.
- **Documents are detail memories:** no attachment system. `car.md` (summary) links to
  `car-lease-details.md` (the contract as Markdown), which is marked `verbatim: true`: the curator may
  move, rename, link or expire it, never edit its text. Non-Markdown input is converted with
  markitdown (by the harness, or by Stafett).
- **Sign-in:** OAuth exactly like pidge-mcp (own OAuth 2.1 authorization server, Microsoft sign-in,
  email allowlist that lists only Kristofer). Storage is per user regardless.
- **Models through Ailloy:** router = Microsoft Decision-1.1 (scores fixed options, 32K input, cannot
  generate); curator = GPT-6.2 Sol. Both are Ailloy nodes, swapped by config.

## Approaches considered

1. **Skill-format files + decision-model router + LLM curator (chosen).** One Markdown blob per
   memory, a small index blob, Decision-1.1 picks which memories an intent needs, GPT-6.2 Sol writes.
   Cheap reads, readable storage, curation where it matters.
2. Vector store with embeddings for recall. Good at fuzzy search, but opaque storage and no clear
   "nothing matches"; the decision model answers relevance directly. Embeddings stay an option as a
   pre-filter if the index grows into the thousands.
3. One big Markdown document per user, rewritten by the LLM every time. Simplest, but every recall
   pays for the whole document and one bad rewrite damages everything.

## The memory file

```markdown
---
name: bookkeeping-reporting
description: Use when doing MKLab bookkeeping, VAT returns or monthly reporting.
kind: lasting            # lasting | fading | reminder
due: 2027-03-14          # reminders tied to a date (optional)
repeat: yearly           # yearly | monthly | weekly (optional, with due)
notice_days: 7           # show a dated reminder this many days ahead (default 7)
expires: 2026-12-22      # fading memories (default: 14 days after the last update)
verbatim: false
detail: false            # detail memories are only returned when asked for
links: [mklab-accounts]
aliases: [bookkeeping]   # old names after a restructure, so they still resolve
created: 2026-12-08T10:00:00Z
updated: 2026-12-08T10:00:00Z
---
How reports are done ...

## Change log
- 2026-12-08T10:00:00Z · Claude Cowork · agree on reporting format · created
```

Names are lowercase slugs (`a-z`, `0-9`, `-`, at most 64). The change log is the appendix: the body
above it is always the coherent current truth. Each memory keeps its newest 50 log lines.

**Secrets:** before any write, passwords, private keys, API keys/tokens and card numbers (Luhn-valid)
are masked as `[masked: card number]`. This applies to verbatim memories too.

## Storage

Per user, under a prefix derived from a hash of the sign-in (as pidge does):
`<user>/<name>.md`, the index `<user>/_index.json` (name, description, kind, due, repeat,
notice_days, expires, verbatim, detail, aliases, updated; rebuilt from the files when missing or
corrupt), and archived memories under `<user>/archive/<name>-<timestamp>.md`. Nothing is hard
deleted by the curator. The hosted server uses Azure Blob Storage through its managed identity; the
CLI uses a folder (`~/.local/share/stafett/memories`, or `STAFETT_MEMORY_DIR`). Writes use ETags so
two harnesses writing at once do not overwrite each other (retry on conflict).

## Operations (MCP tools)

Every call takes `intent` (what the user asked, a few words) and `harness` (e.g. "Claude Cowork",
"ChatGPT Dot"). Every answer starts with due reminders, if any.

- `checkin(intent, harness)`: start of a conversation. Due reminders, recent hand-offs (fading
  memories updated in the last 3 days, from other harnesses first) and memories the router picks for
  the intent, as short summaries. Also housekeeping: expire fading memories, roll repeating reminders.
- `recall(intent, harness, names?, details?, log?)`: the full text of the memories an intent needs
  (router), or of the named ones. `details=true` follows links into detail memories, `log=true`
  includes change logs.
- `remember(intent, harness, content, kind?, about?, due?, repeat?, document?)`: share something.
  The curator places it: update an existing memory, merge, or create. `document` (`{title, markdown}`
  or `{title, base64, filename}`) stores a verbatim detail memory plus a summary link. Answers with
  what changed and the one line to tell the user.
- `forget(intent, harness, names?, what?)`: archive named memories, or have the curator remove a
  described piece of information ("don't share that").
- `log(intent, harness, names?, since?)`: who did what, across memories, newest first.
- `reorganize(intent, harness)`: the curator looks at everything and restructures (merge, split,
  rename with aliases, sharpen descriptions). It also runs on its own after every 20 changes.

## Router

Decision-1.1 through Ailloy `eval`: one yes/no question per candidate memory ("does this memory help
with the intent?"), all in one call, batched by 40, answered as probabilities. Memories at or above
0.5 are returned, best first, at most 6. If no AI is configured or it fails, a keyword scorer over
name, description and aliases is the fallback (and is what the tests use).

## Curator

GPT-6.2 Sol through Ailloy `chat`, asked for a JSON plan: a list of actions (`create`, `update`,
`archive`), each with the full new frontmatter fields and body, and `tell_user`. The engine validates
the plan (slugs, verbatim bodies untouched, no unknown kinds, size limits), masks secrets, writes the
files, appends change-log lines, and updates the index. If the curator is unavailable, `remember`
still works: the content is appended to the memory named in `about`, or saved as a new memory named
from its first words, and the next curator run tidies it up.

## Hosted server (`stafett-mcp`, not published to crates.io)

A port of pidge-mcp's OAuth layer without the mailbox parts: RFC 9728 discovery, RFC 7591 dynamic
client registration, authorization code + PKCE, Microsoft sign-in (openid, email, profile), consent
page, one-browser cookies, signed JWT tokens, rotating refresh tokens, `STAFETT_MCP_ALLOWED_EMAILS`.
The bearer middleware attaches the user; no tool takes a user id. MCP over streamable HTTP without
sessions. Deployed to Azure Container Apps with Bicep, Key Vault for the signing key and user
records, a storage account with a `memories` container, managed identity for Blob, Key Vault and
Foundry. AI config through `STAFETT_MCP_AI_CONFIG` (an Ailloy config without keys).

## CLI (`stafett`)

`stafett mcp serve` (stdio MCP over the local folder), `stafett checkin|recall|remember|forget|log|
reorganize` (same operations), `stafett list`, `stafett skill` (prints the SKILL.md that tells a
harness how to use Stafett), `stafett ai`, completions.

## Left to the builder

Exact prompt wording, batch sizes, thresholds and limits, and the page design of the consent pages.
