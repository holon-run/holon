# syntax=docker/dockerfile:1.7

FROM node:24.22.1-bookworm-slim AS web-builder

WORKDIR /src/packages/api-sdk
COPY packages/api-sdk/package.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm install
COPY packages/api-sdk/ ./
RUN npm run build

WORKDIR /src/packages/conversation-sdk
COPY packages/conversation-sdk/package.json packages/conversation-sdk/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm ci
COPY packages/conversation-sdk/ ./
RUN npm run build

WORKDIR /src/packages/app-sdk
COPY packages/app-sdk/package.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm install
COPY packages/app-sdk/ ./
RUN npm run build

WORKDIR /src/web-gui/app
COPY web-gui/app/package.json web-gui/app/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm ci
COPY web-gui/app/ ./
COPY tests/fixtures/client-wire/task-result-inputs.json /src/tests/fixtures/client-wire/task-result-inputs.json
COPY tests/fixtures/agent-status-display.json /src/tests/fixtures/agent-status-display.json
COPY connectors/categories.json /src/connectors/categories.json
RUN npm run build

FROM rust:bookworm AS rust-builder

# Optional release-identity override for build.rs; empty keeps the
# Cargo.toml version, so dev/local image builds are unaffected.
ARG HOLON_PKG_VERSION_OVERRIDE=

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        cmake \
        libclang-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .
COPY --from=web-builder /src/web-gui/app/dist ./web-gui/app/dist
COPY --from=web-builder /src/packages/app-sdk/dist ./packages/app-sdk/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git/db,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    if [ -n "$HOLON_PKG_VERSION_OVERRIDE" ]; then export HOLON_PKG_VERSION_OVERRIDE="$HOLON_PKG_VERSION_OVERRIDE"; fi \
    && cargo build --release --locked \
    && cp target/release/holon /tmp/holon

FROM debian:bookworm-slim AS runtime

ARG OCI_VERSION=dev
ARG OCI_REVISION=unknown
ARG OCI_SOURCE=https://github.com/holon-run/holon

LABEL org.opencontainers.image.version="${OCI_VERSION}" \
      org.opencontainers.image.revision="${OCI_REVISION}" \
      org.opencontainers.image.source="${OCI_SOURCE}"

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        ca-certificates \
        curl \
        git \
        gzip \
        openssh-client \
        tar \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --home-dir /var/lib/holon --uid 10001 holon \
    && mkdir -p /workspace \
    && chown holon:holon /workspace

COPY --from=rust-builder /tmp/holon /usr/local/bin/holon

ENV HOME=/var/lib/holon \
    HOLON_HOME=/var/lib/holon \
    HOLON_WORKSPACE_DIR=/workspace \
    PORT=7878

WORKDIR /workspace
USER holon

# serve listens on 0.0.0.0:$PORT (image default 7878); container platforms
# such as Railway inject PORT and take precedence over this default.
EXPOSE 7878

ENTRYPOINT ["holon"]
CMD ["serve"]
