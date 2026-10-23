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

# Запуск
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home bot \
    && mkdir /data && chown bot:bot /data

WORKDIR /app
COPY --from=builder /build/target/release/bot /app/bot

USER bot
ENV DATABASE_URL=sqlite:///data/bot.db \
    RUST_LOG=info
VOLUME /data
CMD ["/app/bot"]
