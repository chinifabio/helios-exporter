FROM rust:1-alpine AS builder
WORKDIR /app

RUN apk add --no-cache musl-dev

COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src target/release/helios-exporter target/release/deps/helios_exporter*

COPY src ./src
RUN cargo build --release --locked

FROM alpine:3 AS runtime
LABEL org.opencontainers.image.source="https://github.com/chinifabio/helios-exporter" \
      org.opencontainers.image.description="Prometheus exporter for Solarman V5 loggers"

RUN apk add --no-cache libgcc \
    && addgroup -S helios \
    && adduser -S -G helios helios

COPY --from=builder /app/target/release/helios-exporter /usr/local/bin/helios-exporter

USER helios
EXPOSE 9105
ENTRYPOINT ["/usr/local/bin/helios-exporter"]
