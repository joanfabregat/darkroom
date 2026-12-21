# syntax=docker/dockerfile:1
#
# darkroom: one image for Cloudflare Containers, Cloud Run, Kubernetes and `docker run`.
#
#   docker build -t darkroom .                 # runtime image
#   docker build --target test -t darkroom-test .   # runs the end-to-end tests while building
#
# Runtime tools come from Debian trixie packages: libvips 8.16 (with libheif,
# libde265 and an AV1 encoder), ffmpeg 7.1 (with libx264 and zimg) and exiftool.
# See THIRD_PARTY.md for their licences and where to get their source code.

ARG DEBIAN=trixie

# ---------------------------------------------------------------- tools
FROM debian:${DEBIAN}-slim AS tools
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      libvips-tools \
      libheif-plugin-libde265 \
      libheif-plugin-aomenc \
      libheif-plugin-dav1d \
      ffmpeg \
      libimage-exiftool-perl \
      ca-certificates \
      tini \
 && rm -rf /var/lib/apt/lists/*

# ---------------------------------------------------------------- build
FROM rust:1-slim-${DEBIAN} AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p darkroom \
 && cp target/release/darkroom /usr/local/bin/darkroom

# ---------------------------------------------------------------- test
# The tools plus a Rust toolchain: runs every test, including the ones that need
# vips, ffmpeg and exiftool (gated by DARKROOM_E2E=1).
FROM tools AS test
COPY --from=build /usr/local/cargo /usr/local/cargo
COPY --from=build /usr/local/rustup /usr/local/rustup
ENV PATH=/usr/local/cargo/bin:$PATH RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    DARKROOM_E2E=1 cargo test --locked --workspace --no-fail-fast -- --nocapture

# ---------------------------------------------------------------- runtime
FROM tools AS runtime
RUN useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin darkroom
COPY --from=build /usr/local/bin/darkroom /usr/local/bin/darkroom
COPY config/darkroom.toml /etc/darkroom/darkroom.toml
ENV DARKROOM_CONFIG=/etc/darkroom/darkroom.toml \
    TMPDIR=/tmp \
    RUST_LOG=info
USER 10001:10001
EXPOSE 8080
# Only /tmp needs to be writable: run with a read-only root filesystem.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/darkroom"]
# `docker run IMAGE process /in/photo.jpg --out /out` works too.
CMD ["serve"]
