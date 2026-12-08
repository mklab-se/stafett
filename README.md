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
  <strong>stafett 0.0.1</strong> is here: the name is claimed, and the shared memory for your AI
  harnesses is on its way.<br>
  <a href="CHANGELOG.md"><strong>What's new</strong></a>
</p>

# stafett

**Shared memory for all your AI harnesses.** *Stafett* is Swedish for relay race: one runner hands
the baton to the next. Here the runners are Claude, ChatGPT (Dot, Codex), Gemini, Microsoft Copilot,
GitHub Copilot and whatever comes next, and the baton is what you have been doing and how you want
things done.

Today each harness remembers only what happened inside it. Agree on how to do the bookkeeping with
one, and the next one has no idea. Read your mail with one, and the one on your laptop an hour later
cannot pick up where it left off. Stafett is one memory that all of them write to and recall from.

> **Status:** 0.0.1 only reserves the name and ships the shared plumbing. The memory service itself
> is being designed now.

### Planned

- A hosted **MCP server** (like [pidge](https://github.com/mklab-se/pidge)'s) that any harness can
  connect to, with tools to store memories, recall the right context and report what a session did
- Memories as **Markdown files in Azure Blob Storage**, created, refined, merged and retired as new
  information arrives
- **AI-curated memory** via [Ailloy](https://crates.io/crates/ailloy): near-duplicates from different
  harnesses are merged into one memory, and when they conflict the newest is taken as the likely truth
- **Provenance without silos**: every memory records which harness, session and time it came from,
  but memories are shared, never kept per agent
- **Hand-offs**: a harness can see what another one was doing ("you worked on mail with Dot this
  morning, and there is now a reply from XYZ") and offer to continue

### Already in place

- 🤖 An `ai` command backed by [**Ailloy**](https://crates.io/crates/ailloy), MKLab's shared AI config
- 🐚 Static **and** dynamic shell completions
- 🔔 A background **crates.io update checker** (`STAFETT_NO_UPDATE_CHECK=1` turns it off)
- 🍺 Releases to **crates.io**, **GitHub Releases** (with SBOMs) and **Homebrew**

## Build & run

```sh
cargo run                    # banner and status
cargo run -- --help          # show the CLI help
cargo run -- version         # banner + version
cargo run -- ai              # AI status (via Ailloy)
cargo run -- completion zsh  # generate a zsh completion script
cargo test --workspace       # run the unit tests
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

To call a model from your own commands, use `ailloy::Client`; see `crates/stafett/src/commands/ai.rs`
for where the integration lives.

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

The CLI lives in `crates/stafett` and reusable logic in `crates/stafett-core`. To add a
command: declare it in `cli.rs` (`Commands` enum), add a module under `commands/`, and wire the
dispatch arm in `Cli::run`. See [CLAUDE.md](CLAUDE.md) for the architecture in more detail.

## License

[MIT](LICENSE) © Kristofer Liljeblad
