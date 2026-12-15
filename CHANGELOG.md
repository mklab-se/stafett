# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-15

### Changed

- Ailloy 5.0.1. `stafett ai config` asks plain questions, one line at a time, instead of opening a
  full-screen dashboard
- Minimum supported Rust version is 1.89 (was 1.88), as Ailloy requires

## [0.1.0] - 2026-12-08

### Added

- The shared memory. Seven operations for any harness (`checkin`, `recall`, `remember`, `forget`,
  `log`, `list`, `reorganize`), each called with the harness's intent.
- Memories in skill format: Markdown with SKILL.md-style frontmatter, a coherent body and a change
  log of who did what. Three kinds: lasting, fading (about two weeks) and reminders (dated, yearly,
  monthly, weekly, or tied to a situation), and due reminders lead every answer.
- Routing with Microsoft Decision-1.1 and curation with GPT-6.2 Sol, both through Ailloy: merging
  near duplicates with the newest winning, taking information back, and restructuring everything
  when the structure stops fitting (also on its own every 20 changes). Keyword routing when no AI is
  configured.
- Documents kept verbatim as detail memories, converted with markitdown.
- Secrets (passwords, keys, tokens, card numbers) masked before anything is written.
- CLI commands for every operation, `stafett mcp serve` (stdio) and `stafett skill`.
- The hosted MCP server at https://stafett.mklab.se/mcp: Microsoft sign-in through its own OAuth 2.1
  server, an allowlist, one Blob Storage folder per user, deployed to Azure Container Apps.
- `docs/connect.md`: connecting Claude, ChatGPT, Gemini and Copilot.

## [0.0.1] - 2026-12-08

### Added

- Initial release that reserves the `stafett` name on crates.io, GitHub Releases and Homebrew.
  It ships the plumbing only: the `ai` command (Ailloy), shell completions, the update checker
  (`STAFETT_NO_UPDATE_CHECK` turns it off) and the banner. The shared memory service is coming.

[Unreleased]: https://github.com/mklab-se/stafett/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/mklab-se/stafett/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/mklab-se/stafett/releases/tag/v0.0.1
