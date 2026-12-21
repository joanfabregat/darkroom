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

# ---------------------------------------------------------------- deps
# The dependencies alone, against empty sources. This layer (and the compiled
# dependencies built on it below) stays cached until Cargo.toml or Cargo.lock
# changes, so a code change only recompiles darkroom itself.
FROM rust:1-slim-${DEBIAN} AS deps
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/darkroom/Cargo.toml crates/darkroom/
RUN mkdir -p crates/darkroom/src crates/darkroom/tests \
 && echo 'fn main() {}' > crates/darkroom/src/main.rs \
 && touch crates/darkroom/src/lib.rs \
 && cargo fetch --locked

# ---------------------------------------------------------------- build
FROM deps AS build
RUN cargo build --release --locked -p darkroom
COPY crates crates
# COPY keeps the files' original times; make them newer than the placeholders.
RUN find crates -name '*.rs' -exec touch {} + \
 && cargo build --release --locked -p darkroom \
 && cp target/release/darkroom /usr/local/bin/darkroom

# ---------------------------------------------------------------- test
# The tools plus a Rust toolchain: runs every test, including the ones that need
# vips, ffmpeg and exiftool (gated by DARKROOM_E2E=1).
FROM tools AS test
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev && rm -rf /var/lib/apt/lists/*
COPY --from=deps /usr/local/cargo /usr/local/cargo
COPY --from=deps /usr/local/rustup /usr/local/rustup
ENV PATH=/usr/local/cargo/bin:$PATH RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
WORKDIR /src
COPY --from=deps /src /src
RUN cargo test --locked --workspace --no-run
COPY crates crates
RUN find crates -name '*.rs' -exec touch {} + \
 && DARKROOM_E2E=1 cargo test --locked --workspace --no-fail-fast -- --nocapture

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
