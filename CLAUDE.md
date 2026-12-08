# CLAUDE.md

Guidance for Claude Code (and other agents) working in this repository.

## What this is

`stafett` (Swedish for relay race) is a shared memory for AI harnesses: Claude, ChatGPT (Dot,
Codex), Gemini, Microsoft Copilot, GitHub Copilot and others store context, instructions and
memories in one place and recall them from any harness. It augments a harness's own memory, never
replaces it. Hosted as an MCP server like pidge's (`../pidge/`) at https://stafett.mklab.se/mcp;
memories are Markdown files in skill format (SKILL.md-style frontmatter) in Azure Blob Storage, one
folder per user. The design is `docs/superpowers/specs/2026-12-08-stafett-design.md`.

## Template lineage

> The references in this section intentionally point at the upstream template, not at stafett.

- **Upstream template:** https://github.com/mklab-se/rusty-tmpl
- **Likely local clone:** `../rusty-tmpl/` (sibling directory under the same parent)

This repository was scaffolded from that template, which carries the shared MKLab CLI conventions
(workspace layout, clap CLI, Ailloy `ai` command, update checker, CI/release pipeline, `/release`
skill). Use the lineage in both directions:

- **Pulling improvements in:** when the template gains a fix or new convention, compare against
  `../rusty-tmpl/` and port the relevant change here, adapting the `rusty-tmpl` name to this tool.
- **Pushing improvements back:** if you discover a fix or better pattern here that is *generic*
  (not specific to this tool's domain), consider contributing it upstream to `mklab-se/rusty-tmpl`
  so every future tool benefits. Generalize it (strip tool-specific names/logic) before doing so.

When working from the local clone, prefer reading `../rusty-tmpl/` directly to diff conventions; fall
back to the GitHub URL if the sibling directory isn't present.

## Architecture

A four-crate Cargo workspace (`default-members` is the CLI, so `cargo run` runs `stafett`):

- `crates/stafett-core/`: framework-agnostic library (no clap/tokio).
  - `memory.rs`: the memory file. `Front` (frontmatter: name, description, kind, due, repeat,
    notice_days, expires, verbatim, detail, links, aliases, created, updated), the body, and the
    `## Change log` appendix (`LogLine`, at most 50 kept). `Memory::parse`/`render`/`record`,
    `for_harness(with_log)`, `valid_name`, `slugify`.
  - `mask.rs`: `mask_secrets` masks passwords, keys, tokens and Luhn-valid card numbers. Every write
    goes through it.
  - `store.rs`: the `MemoryStore` async trait (`list`/`get`/`put` with `Cond::IfMatch`/`IfNoneMatch`
    ETags/`delete`) and `DirStore` (a local folder).
  - `config.rs` (`router_node`, `curator_node`, `memory_dir`), `paths.rs` (XDG; `memory_dir()`
    honours `STAFETT_MEMORY_DIR`), `error.rs`.
- `crates/stafett-engine/`: the operations, shared by the CLI and the hosted server.
  - `lib.rs`: `Engine` (store, `Ai`, clock, optional `Converter` for documents, a write mutex) and
    `Engine::run(op, args)`.
  - `ops.rs`: `checkin`, `recall`, `remember`, `forget`, `log`, `list`, `reorganize`, with JSON
    schemas in `OPS`. Every answer starts with the due-reminders block. `reorganize_if_due` runs in
    the background after 20 changes.
  - `index.rs`: `_index.json` (a cache, rebuilt from the files when missing or corrupt), aliases,
    reading, conditional writes, `archive/` (nothing is hard deleted).
  - `router.rs`: Decision-1.1 yes/no per memory description (batches of 40, threshold 0.5), with a
    keyword fallback when there is no AI.
  - `curator.rs`: the curator prompt, its JSON plan (`create`/`update`/`archive`, `rename_from`,
    `aliases`, `tell_user`) and `apply`, which validates it and never rewrites verbatim bodies.
  - `reminders.rs`: what is due, yearly/monthly/weekly roll-over, fading expiry.
  - `ai.rs`: `Ai` (router via the `eval` capability, curator via `chat`), node defaults.
  - `playbook.rs`: the MCP instructions and `stafett skill` text. `mcp.rs` (feature `mcp`): the rmcp
    `StafettServer<S: EngineSource>`.
- `crates/stafett/`: the CLI. `commands/memory.rs` wires the operations to a local `DirStore`, the
  `markitdown` converter and `mcp serve` (stdio). `commands/ai.rs`: Ailloy (`eval`, `chat`).
- `crates/stafett-mcp/` (`publish = false`): the hosted server, ported from pidge-mcp: its own OAuth
  2.1 server (Microsoft sign-in, allowlist, PKCE, rotating refresh tokens), a Blob `MemoryStore`
  per user (managed identity), a per-user engine cache. Deployed by `deploy/azure` and the deploy
  job in `release.yml`.

## Adding a command

1. Add a variant to `Commands` in `cli.rs` (with a doc comment; it becomes the help text).
2. Add a `pub mod <name>;` in `commands/mod.rs` and implement `pub async fn run(...) -> anyhow::Result<()>`.
3. Add the dispatch arm in `Cli::run`.

## AI integration

`commands/ai.rs` wraps [Ailloy](https://crates.io/crates/ailloy) via its `config_tui` helpers and the
shared global config (`~/.config/ailloy/config.yaml`). To call a model from a command, use
`ailloy::Client`. The capability list is the `CAPABILITIES` const in `ai.rs` (`["eval", "chat"]`): the
router uses `eval` (Decision-1.1), the curator `chat` (gpt-6.2-sol).

## Conventions

- Edition 2024, MSRV 1.88 (`[workspace.package]`; set by Ailloy, 1.88 since 2.x and still in 3.0).
- All deps are declared in the root `[workspace.dependencies]` and inherited with `.workspace = true`.
  Current majors: clap 4.6, tokio 1.54, colored 3, dirs 7, thiserror 2, ailloy 4.0, reqwest 0.13.
  YAML is `serde_norway` 0.9, the maintained drop-in fork of the deprecated `serde_yaml`
  (chosen fleet-wide 2026-10-07).
- Building from source on Windows needs NASM and CMake on `PATH`, because `aws-lc-rs`
  (reqwest's TLS crypto backend) compiles optimized assembly routines at build time. macOS and Linux need nothing extra.
  The release workflow's Windows leg installs NASM via `ilammy/setup-nasm@v1`; CMake and MSVC are
  already on the `windows-latest` image.
- CI gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`. CI runs the latest stable toolchain, so run the gates on an up-to-date
  local toolchain (new clippy lints otherwise surface only in CI).
- `README.md` opens with the logo, the badges and then a centred "What's new" callout
  (`<strong>tool X.Y</strong> is here: ...` plus a `What's new` link to `CHANGELOG.md`). Refresh the
  callout on every minor/major release; generated tools inherit it.
- Releases go through the `/release` skill (`.claude/skills/release/`) → tag push → `release.yml`. The
  skill updates the toolchain and dependencies first, then watches the workflow. `release.yml` builds
  binaries with `cargo auditable` and attaches a per-target CycloneDX SBOM (`.cdx.json`) to the
  GitHub Release alongside the archives.

## Writing style

- **No em-dashes (U+2014), anywhere:** docs, CHANGELOG, code comments, doc comments, CLI help text,
  error messages, test strings, commit messages and PR descriptions. Use a comma where it works;
  otherwise a colon, parentheses, or a new sentence. If Rust code genuinely needs the character at
  runtime, write the escape `\u{2014}`, never the literal. CI enforces this (the "No em-dashes"
  step in `ci.yml`); check locally with `git grep -nIP '\x{2014}'`.

## Dependency Policy

We keep this tool's dependencies at their latest compatible versions, not just the versions that
happen to still compile. Staying current is the default, not something we get to eventually:
letting dependencies drift is how technical debt accumulates unnoticed until a security advisory or
a forced breaking upgrade makes it urgent. When a newer major is available and there's no concrete,
documented reason not to take it (see any `# Stays on ...` comments in `Cargo.toml` for the current
exceptions and why), take it during the next maintenance round rather than deferring it. This
applies to every tool scaffolded from this template too; the cross-repo `maintaining-rust-tools`
skill drives it for the whole fleet (ailloy + cosq + deemer + honk + mdeck + pidge + rigg + skiss + stafett).
