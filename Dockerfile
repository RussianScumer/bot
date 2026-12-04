# Сборка
FROM rust:1-bookworm AS builder
WORKDIR /build

# Кэш зависимостей: собираем их отдельно от исходников
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src

COPY src ./src
COPY migrations ./migrations
RUN touch src/main.rs && cargo build --release

# Сборка веб-приложения
FROM node:22-bookworm-slim AS webapp
WORKDIR /build

# pnpm той версии, что зафиксирована в package.json (packageManager)
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
RUN corepack enable pnpm

# Кэш зависимостей: ставим их отдельно от исходников
COPY webapp/package.json webapp/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile

COPY webapp/index.html webapp/tsconfig.json webapp/vite.config.ts ./
COPY webapp/src ./src
COPY webapp/public ./public
RUN pnpm build && chmod -R a+rX dist

# Запуск
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home bot \
    && mkdir /data && chown bot:bot /data

WORKDIR /app
COPY --from=builder /build/target/release/bot /app/bot
COPY --from=webapp /build/dist /app/webapp

USER bot
ENV DATABASE_URL=sqlite:///data/bot.db \
    UPLOADS_DIR=/data/uploads \
    RUST_LOG=info
VOLUME /data
CMD ["/app/bot"]
