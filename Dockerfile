FROM node:22-bookworm-slim AS web-builder

WORKDIR /web
RUN corepack enable && corepack prepare pnpm@10 --activate
COPY packages/sdk ./packages/sdk
COPY apps/web ./apps/web
RUN pnpm --dir packages/sdk install --frozen-lockfile && pnpm --dir packages/sdk run build \
    && pnpm --dir apps/web install --frozen-lockfile && pnpm --dir apps/web run build

FROM rust:1.100.0-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY xtask ./xtask
COPY --from=web-builder /web/apps/web/dist ./apps/web/dist

RUN cargo build --release --locked -p gesang-cli -p gesang-node -p gesang-mcp

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 gesang \
    && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/gesang --create-home gesang

ENV GESANG_DATA_DIR=/var/lib/gesang
ENV GESANG_BIND_ADDR=0.0.0.0:8080

COPY --from=builder /src/target/release/gesang /usr/local/bin/gesang
COPY --from=builder /src/target/release/gesang-node /usr/local/bin/gesang-node
COPY --from=builder /src/target/release/gesang-mcp /usr/local/bin/gesang-mcp
COPY docker/entrypoint.sh /usr/local/bin/gesang-entrypoint
RUN chmod +x /usr/local/bin/gesang-entrypoint

USER 10001:10001
WORKDIR /var/lib/gesang
VOLUME ["/var/lib/gesang"]
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/gesang-entrypoint"]
