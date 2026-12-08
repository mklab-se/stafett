# Build context: repository root (see deploy/azure/deploy.sh).
#
# Stage 1 compiles the workspace's `stafett-mcp` binary; stage 2 ships the
# binary on a slim Python base that carries Microsoft's `markitdown` (used by
# `remember` to turn PDF/Office documents into Markdown), running as an
# unprivileged system user.

FROM rust:1-bookworm AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p stafett-mcp \
 && strip target/release/stafett-mcp

FROM python:3.13-slim-bookworm
RUN pip install --no-cache-dir "markitdown[pdf,docx,xlsx,pptx]==0.1.8" \
 && useradd --system --uid 65532 --create-home stafett
COPY --from=builder /src/target/release/stafett-mcp /usr/local/bin/stafett-mcp
ENV PORT=8080 \
    STAFETT_MCP_MARKITDOWN=/usr/local/bin/markitdown
EXPOSE 8080
USER stafett
ENTRYPOINT ["/usr/local/bin/stafett-mcp"]
