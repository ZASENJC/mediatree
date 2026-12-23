# syntax=docker/dockerfile:1.7

FROM --platform=$BUILDPLATFORM node:22-alpine AS frontend-build
WORKDIR /build
COPY frontend/ ./
RUN --mount=type=cache,target=/root/.npm npm ci --legacy-peer-deps --no-audit --no-fund
RUN npm run build

FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie AS rust-build
ARG TARGETARCH
# Must match the tag above: it overrides rust-toolchain.toml, and any other name
# would be a second toolchain without the targets installed below.
ENV RUSTUP_TOOLCHAIN=1.100.1 \
    RUSTUP_AUTO_INSTALL=0
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends gcc libc6-dev \
      gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
      gcc-x86-64-linux-gnu libc6-dev-amd64-cross; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu wasm32-wasip2
WORKDIR /src
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
COPY VERSION LICENSE THIRD_PARTY_NOTICES.md ./
COPY contracts ./contracts
COPY rust ./rust
COPY scripts/build-rust-app.sh ./scripts/
COPY --from=frontend-build /build/dist ./frontend/dist
ARG CARGO_BUILD_JOBS=
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/target,id=mediatree-target-$TARGETARCH \
    CARGO_TARGET_DIR=/target sh scripts/build-rust-app.sh "linux-$TARGETARCH" /out/base

FROM scratch AS app-dir
COPY --from=rust-build /out/base /

FROM debian:trixie-slim
ARG MEDIATREE_VERSION=unknown
LABEL org.opencontainers.image.title="MediaTree" \
      org.opencontainers.image.source="https://github.com/ZASENJC/mediatree" \
      org.opencontainers.image.version=$MEDIATREE_VERSION

ARG INCLUDE_FULL_CJK_FONTS=false
ARG INCLUDE_EMOJI_FONT=false
RUN set -eux; \
    apt-get update; \
    packages="ca-certificates curl ffmpeg fontconfig fonts-wqy-microhei tzdata"; \
    if [ "$INCLUDE_FULL_CJK_FONTS" = "true" ]; then packages="$packages fonts-noto-cjk"; fi; \
    if [ "$INCLUDE_EMOJI_FONT" = "true" ]; then packages="$packages fonts-noto-color-emoji"; fi; \
    apt-get install -y --no-install-recommends $packages; \
    rm -rf \
      /var/lib/apt/lists/* \
      /usr/share/doc/* \
      /usr/share/man/* \
      /usr/share/info/* \
      /usr/share/lintian \
      /usr/share/locale/* \
      /var/cache/debconf/*-old

ARG INCLUDE_DOCKER_CLI=false
RUN if [ "$INCLUDE_DOCKER_CLI" = "true" ]; then \
      install -m 0755 -d /etc/apt/keyrings && \
      curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc && \
      chmod a+r /etc/apt/keyrings/docker.asc && \
      echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian trixie stable" > /etc/apt/sources.list.d/docker.list && \
      apt-get update && \
      apt-get install -y --no-install-recommends docker-ce-cli && \
      rm -rf /var/lib/apt/lists/*; \
    fi

# Compose may start the container as any PUID, so nothing here depends on the user.
RUN useradd --uid 1000 --create-home --shell /usr/sbin/nologin mediatree \
    && mkdir -p /app/data /opt/mediatree/keys \
    && chown mediatree:mediatree /app/data
COPY --from=rust-build /out/base /opt/mediatree/base
COPY docker/keys/ /opt/mediatree/keys/
# Containers rebuilt by the Python updater, and custom compose files, start this path.
# The sign-in page tells users to run `mt-host reset-admin`.
RUN ln -s /opt/mediatree/base/bin/mt-host /usr/local/bin/mediatree-entrypoint \
    && ln -s /opt/mediatree/base/bin/mt-host /usr/local/bin/mt-host

ENV MEDIA_ROOT=/media \
    DATA_DIR=/app/data \
    MEDIATREE_BASE_DIR=/opt/mediatree/base \
    SCAN_ON_STARTUP=true
ARG PORT=80
ENV PORT=$PORT
EXPOSE $PORT

USER mediatree

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS --noproxy '*' "http://127.0.0.1:${PORT}/api/health" || exit 1

CMD ["/usr/local/bin/mediatree-entrypoint"]
