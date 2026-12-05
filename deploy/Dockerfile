# Stage 1: Build Preact SPA Web UI
FROM node:20-bookworm-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build Pure-Rust SWatch Core binary (Zero C++/OpenCV/FFmpeg/OpenSSL)
FROM rust:slim-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY migrations/ ./migrations/
COPY deploy/ ./deploy/
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked

# Stage 3: Minimal Runtime Image
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates smartmontools tzdata \
    && rm -rf /var/lib/apt/lists/*
COPY --from=rust-builder /app/target/release/swatch /usr/local/bin/swatch
RUN ln -sf /usr/local/bin/swatch /usr/local/bin/sw && mkdir -p /var/lib/swatch
VOLUME ["/var/lib/swatch"]
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/swatch"]
CMD ["start", "--host", "0.0.0.0", "--data-dir", "/var/lib/swatch"]
