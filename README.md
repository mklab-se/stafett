<p align="center"><img src="https://raw.githubusercontent.com/mklab-se/stafett/main/media/stafett-horizontal.png" width="600"></p>

<p align="center">
<a href="https://github.com/mklab-se/stafett/actions/workflows/ci.yml"><img src="https://github.com/mklab-se/stafett/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
<a href="https://crates.io/crates/stafett"><img src="https://img.shields.io/crates/v/stafett.svg" alt="crates.io"></a>
<a href="https://github.com/mklab-se/stafett/releases/latest"><img src="https://img.shields.io/github/v/release/mklab-se/stafett" alt="GitHub Release"></a>
<a href="https://github.com/mklab-se/homebrew-tap/blob/main/Formula/stafett.rb"><img src="https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Fmklab-se%2Fhomebrew-tap%2Fmain%2FFormula%2Fstafett.rb&search=%5Cd%2B%5C.%5Cd%2B%5C.%5Cd%2B&label=homebrew&prefix=v&color=orange" alt="Homebrew"></a>
<a href="https://github.com/mklab-se/stafett/blob/main/LICENSE"><img src="https://img.shields.io/crates/l/stafett.svg" alt="License"></a>
</p>

<!-- "What's new" callout: keep it right after the badges and refresh it on every minor/major
     release (version and a one-line summary of the headline changes). Only link CHANGELOG.md. -->
<p align="center">
  <strong>stafett 0.2</strong> is here: one shared memory for Claude, ChatGPT, Gemini and Copilot,
  hosted as an MCP server with Microsoft sign-in, curated by AI.
  <code>stafett ai config</code> is now a few plain questions.<br>
  <a href="CHANGELOG.md"><strong>What's new</strong></a>
</p>

# stafett

**Shared memory for all your AI harnesses.** *Stafett* is Swedish for relay race: one runner hands
the baton to the next. Here the runners are Claude, ChatGPT (Dot, Codex), Gemini, Microsoft Copilot,
GitHub Copilot and whatever comes next, and the baton is what you have been doing and how you want
things done.

Each harness remembers only what happened inside it. Agree on how to do the bookkeeping with one,
and the next one has no idea. Read your mail with one, and the one on your laptop an hour later
cannot pick up where it left off. Stafett is the shared place they hand things to each other. It
does **not** replace a harness's own memory: each keeps its own, and only what another assistant
should know crosses over.

## How it works

- **Memories in skill format.** Each memory is a Markdown file with SKILL.md-style frontmatter: a
  `name`, a "Use when ..." `description`, and Stafett's own fields (`kind`, `due`, `links`, ...). The
  body is always the coherent current truth; a change log at the end records which harness did what,
  when, and why.
- **Three kinds.** `lasting` (agreements, preferences, how things are done), `fading` (what happened,
  open threads, hand-offs; fades after about two weeks) and `reminder` (shown to you unasked, on a
  date, yearly if you like, or in a situation).
- **A decision model routes.** Every call carries the harness's intent. Microsoft Decision-1.1
  (through [Ailloy](https://crates.io/crates/ailloy)) reads the descriptions and says which memories
  that intent needs, and "none" is a fine answer.
- **A language model curates.** GPT-6.2 Sol files new information where it belongs, merges near
  duplicates (newest wins), takes back what you don't want shared, and restructures everything when
  the structure stops fitting (it also does so on its own every 20 changes). Old names keep working.
- **Documents verbatim.** A whole contract can be kept as a detail memory that is linked from its
  summary and never rewritten.
- **Secrets stay out.** Passwords, keys, tokens and card numbers are masked before anything is
  written.
- **Yours only.** The hosted server signs you in with Microsoft (its own OAuth 2.1 server, like
  [pidge](https://github.com/mklab-se/pidge)), lets only allowlisted addresses in, and keeps every
  user's memories apart.

## The tools a harness gets

| Tool | What it does |
|---|---|
| `checkin` | Start of a conversation: due reminders, recent hand-offs from other harnesses, memories that fit. |
| `recall` | The memories an intent needs (or the named ones), in full; `details` follows links to documents, `log` adds who did what. |
| `remember` | Share something; Stafett files it and gives the one line to tell you. |
| `forget` | Archive memories, or remove a described piece of information. |
| `log` | Who did what, newest first. |
| `list` | Every memory by name, kind and description. |
| `reorganize` | Restructure everything now. |

Connecting each harness: [docs/connect.md](docs/connect.md). The design:
[docs/superpowers/specs/2026-12-08-stafett-design.md](docs/superpowers/specs/2026-12-08-stafett-design.md).

## The CLI

The same operations on a local memory folder (`~/.local/share/stafett/memories`, or
`STAFETT_MEMORY_DIR`), plus a local stdio MCP server:

```sh
stafett checkin "monthly bookkeeping"                      # what's due and what fits
stafett remember "Reports group transactions by VAT code" -i "bookkeeping format"
stafett remember --file lease.pdf --title "Car lease contract" "Lease from XYZ Bil, signed"
stafett recall "car lease" --details                       # read in full, with documents
stafett forget --what "the insurance excess"               # take something back
stafett log                                                # who did what
stafett mcp serve                                          # stdio MCP for local clients
stafett skill                                              # the SKILL.md for harnesses
```

Settings (all optional) go in `~/.config/stafett/config.yaml`: `router_node`, `curator_node`
(Ailloy node ids) and `memory_dir`.

## Build & run

```sh
cargo run                    # banner and where the memories are
cargo run -- --help          # the commands
cargo test --workspace       # the tests
cargo run -p stafett-mcp     # the hosted server, locally (see crates/stafett-mcp)
```

### Install

See [INSTALL.md](INSTALL.md) for Homebrew, `cargo install`, `cargo binstall`, and from-source instructions.

## AI integration (Ailloy)

The `ai` subcommand reuses MKLab's shared [Ailloy](https://crates.io/crates/ailloy) configuration
(`~/.config/ailloy/config.yaml`), so every tool shares the same providers and API keys.

```sh
stafett ai          # show status
stafett ai config   # interactively configure a provider/model
stafett ai test     # send a test message
stafett ai enable   # / disable: toggle AI for this tool
```

Stafett uses two capabilities: `eval` for the router (it prefers the node
`microsoft-foundry/Decision-1.1`) and `chat` for the curator (it prefers
`microsoft-foundry/gpt-6.2-sol`), falling back to your defaults. Without AI the CLI still works:
keyword routing, and new information is filed as is until a curator run tidies it up. The hosted
server has its own Ailloy config (`STAFETT_MCP_AI_CONFIG`), reaching Foundry with its managed
identity.

## Releasing

Releases are driven by the [`/release`](.claude/skills/release/SKILL.md) skill (run it in Claude
Code with `major`, `minor`, or `patch`). It updates the toolchain and dependencies, runs the CI
gates, bumps the version, updates the changelog, then commits, pushes, and tags `vX.Y.Z`. Pushing
the tag triggers `.github/workflows/release.yml`, which:

1. Re-runs the full CI suite
2. Builds [auditable](https://github.com/rust-secure-code/cargo-auditable) binaries for Linux, macOS
   (Intel + ARM), and Windows, with a CycloneDX SBOM per target
3. Creates a GitHub Release with the archives and SBOMs (see
   [INSTALL.md](INSTALL.md#software-bill-of-materials-sbom) for how to read them)
4. Publishes `stafett-core` then `stafett` to crates.io
5. Updates the Homebrew formula in [`mklab-se/homebrew-tap`](https://github.com/mklab-se/homebrew-tap)

### Required secrets

Configure these once on the GitHub repository (these are the same secrets used by the other MKLab tools):

| Secret | Where | Purpose | How to create |
| --- | --- | --- | --- |
| `CARGO_REGISTRY_TOKEN` | Environment **`crates-io`** | Publish to crates.io | [crates.io/settings/tokens](https://crates.io/settings/tokens) → new token with publish scope |
| `HOMEBREW_TAP_TOKEN` | Repository secret | Push the formula to the tap | A GitHub PAT with `repo` scope for `mklab-se/homebrew-tap` |

If `HOMEBREW_TAP_TOKEN` is missing, the release still succeeds; the Homebrew step just logs a warning.

## Development

```sh
cargo fmt --all              # format
cargo clippy --workspace --all-targets -- -D warnings   # lint (matches CI)
cargo test --workspace       # test
```

Four crates: `stafett-core` (the memory format, masking, storage seam), `stafett-engine` (the
operations, router, curator and MCP server handler), `stafett` (the CLI) and `stafett-mcp` (the
hosted server, deployed to Azure Container Apps from `deploy/azure`). See [CLAUDE.md](CLAUDE.md) for
the architecture in more detail.

## License

[MIT](LICENSE) © Kristofer Liljeblad
