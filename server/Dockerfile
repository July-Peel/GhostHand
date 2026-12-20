# GhostHand 2.0 Multi-Stage Container Build (Node 22 Web + Rust Server + Non-root Distroless)
FROM node:22-alpine AS web
WORKDIR /src/web
COPY backend/web/package.json backend/web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY backend/web/ ./
RUN npm run build

FROM rust:bookworm AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
COPY crates/ ./crates/
COPY server/ ./server/
COPY agent/ ./agent/
COPY xtask/ ./xtask/
COPY --from=web /src/web/dist/ ./backend/web/dist/
RUN cargo build --release --package ghosthand-server \
    && install -d /out/rootfs/data \
    && touch /out/rootfs/data/.keep

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=server /src/target/release/ghosthand-server /ghosthand-server
COPY --from=server --chown=65532:65532 /out/rootfs/ /
ENV GH_DATA_DIR=/data GH_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/ghosthand-server"]
