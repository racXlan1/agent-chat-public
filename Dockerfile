# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder
WORKDIR /app

COPY Cargo.toml Cargo.lock LICENSE ./
COPY crates ./crates
COPY apps ./apps
COPY skills ./skills

RUN cargo build --release --locked -p chat-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /srv
COPY --from=builder /app/target/release/chat-server /usr/local/bin/chat-server
COPY LICENSE /usr/share/doc/agent-chat/LICENSE

RUN mkdir -p /data /backups
VOLUME ["/data", "/backups"]

ENV CHAT_BIND=0.0.0.0:8080 \
    CHAT_DB_PATH=/data/chat.db \
    CHAT_BACKUP_DIR=/backups \
    CHAT_BACKUP_INTERVAL_HOURS=24

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/v1/server-info || exit 1

CMD ["chat-server"]
