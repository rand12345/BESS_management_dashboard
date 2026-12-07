ARG UI_STAGE=frontend

FROM --platform=$BUILDPLATFORM node:26-bookworm-slim AS frontend
WORKDIR /build/frontend
COPY frontend/package*.json ./
RUN --mount=type=cache,target=/root/.npm npm ci
COPY frontend/ ./
RUN npm run build && mv dist /dist

# Release builds can supply a named context containing the already built /dist.
FROM ${UI_STAGE} AS ui

FROM --platform=$BUILDPLATFORM rust:1-bookworm AS backend
ARG BUILDARCH
ARG TARGETARCH
ARG BESS_GIT_SHA
WORKDIR /build/backend
RUN set -eux; \
    case "$BUILDARCH" in \
      amd64) arch=x86_64; checksum=70e49664a74374b48b51e6f3fdfbf437f6395d42509050588bd49abe52ba3d00 ;; \
      arm64) arch=aarch64; checksum=ea4b09bfb22ec6f6c6ceac57ab63efb6b46e17ab08d21f69f3a48b38e1534f17 ;; \
      *) exit 1 ;; \
    esac; \
    curl -fsSLo /tmp/zig.tar.xz "https://ziglang.org/download/0.16.0/zig-${arch}-linux-0.16.0.tar.xz"; \
    echo "$checksum  /tmp/zig.tar.xz" | sha256sum -c; \
    mkdir -p /opt/zig; \
    tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    rm /tmp/zig.tar.xz; \
    cargo install --locked cargo-zigbuild --version 0.23.0
ENV PATH="/opt/zig:${PATH}"
COPY backend/Cargo.* backend/build.rs ./
COPY backend/src/ ./src/
COPY config/examples/minimal-sim.toml /build/config/examples/minimal-sim.toml
COPY .env.example /build/.env.example
COPY scripts/release-rustflags.sh /build/scripts/
COPY --from=ui /dist /build/frontend/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/build/backend/target,sharing=locked \
    set -eux; \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-musl ;; \
      arm64) target=aarch64-unknown-linux-musl ;; \
      *) exit 1 ;; \
    esac; \
    rustup target add "$target"; \
    bash ../scripts/release-rustflags.sh cargo zigbuild --locked --release --target "$target" --bin bess-dashboard; \
    install -Dm755 "target/$target/release/bess-dashboard" /runtime/bess-dashboard; \
    mkdir -p /runtime/config /runtime/data

# Includes the Debian CA bundle and tzdata.
FROM gcr.io/distroless/static-debian13:nonroot
COPY --from=backend /runtime/bess-dashboard /usr/local/bin/bess-dashboard
COPY --from=backend --chown=65532:65532 /runtime/config/ /config/
COPY --from=backend --chown=65532:65532 /runtime/data/ /data/
USER 65532:65532
WORKDIR /app
ENV BESS_BIND=0.0.0.0:8080 BESS_CONFIG_DIR=/config BESS_DATA_DIR=/data
VOLUME ["/config", "/data"]
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=5s --start-period=10s \
    CMD ["/usr/local/bin/bess-dashboard", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/bess-dashboard"]
CMD ["run"]
