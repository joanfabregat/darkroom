<p align="center"><img src="docs/logo.svg" alt="darkroom logo: a red safelight" width="120"></p>

# darkroom

[![CI](https://github.com/joanfabregat/darkroom/actions/workflows/ci.yml/badge.svg)](https://github.com/joanfabregat/darkroom/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/joanfabregat/darkroom?include_prereleases&sort=semver)](https://github.com/joanfabregat/darkroom/releases)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg?logo=rust)](https://www.rust-lang.org)
[![Docker](https://img.shields.io/badge/docker-amd64%20%7C%20arm64-2496ED.svg?logo=docker&logoColor=white)](Dockerfile)
[![API contract v1](https://img.shields.io/badge/API-contract%20v1-6f42c1.svg)](https://github.com/joanfabregat/darkroom/issues/1)

**Original in, web-ready outputs and trustworthy metadata out.**

> **Status: beta.** v0.1 is feature-complete against API contract v1 and fully
> tested with synthetic files. It has not yet been run against real iPhone HEIC
> and HDR files or a real S3/R2 bucket.

darkroom is a small, job-based media conversion engine. You point it at an
original photo or video in S3-compatible storage. It writes web-ready versions
back to storage and returns clean, normalised metadata as JSON.

- Photos (JPEG, PNG, WebP, AVIF, TIFF, GIF, iPhone and Samsung HEIC/HEIF) become
  resized AVIF and JPEG files, upright, colour-managed and stripped of all
  metadata, plus a [thumbhash](https://evanw.github.io/thumbhash/) placeholder.
- Videos (MOV and MP4 in HEVC or H.264, including iPhone 10-bit HDR and Dolby
  Vision 8.4, and anything else FFmpeg reads) become a 1080p H.264 MP4 with
  `+faststart`, tone-mapped to SDR, plus a poster image and a short silent
  preview loop.
- Metadata: date taken with its UTC offset (from EXIF, QuickTime, or worked out
  offline from the GPS position), GPS, camera and lens, video facts.

It is one Rust binary that orchestrates mature tools (libvips, FFmpeg, ExifTool),
shipped as one Docker image that runs unchanged on Cloudflare Containers, Google
Cloud Run, Kubernetes or plain `docker run`.

What it does not do: resize on request (use imgproxy for that), serve files,
authenticate end users, keep a database or a queue. The caller does those. RAW
files (DNG, CR2/CR3, NEF, ARW, …) are not supported in v0.1.

## API

The full contract, with every field and error, is in
[issue #1](https://github.com/joanfabregat/darkroom/issues/1) ("API contract v1"
and its amendments).

- `GET /healthz` is always open and returns the darkroom version and the tool versions.
- `POST /v1/jobs` runs one job synchronously and answers when it is done.

```http
POST /v1/jobs
Content-Type: application/json

{
  "job_id": "01JFZ8EXAMPLE",
  "source": { "key": "originals/01JFZ8EXAMPLE.heic" },
  "output": { "prefix": "derived/01JFZ8EXAMPLE/run-1/" },
  "profile": "web-photo"
}
```

A `200` response lists every file written (`outputs`, with role, key, format,
size) and the metadata. Errors have a stable `code` and a `retryable` flag:

| HTTP | `code` | retry? |
|---|---|---|
| 400 | `invalid_request` | no |
| 401 | `unauthorized` | no |
| 404 | `source_not_found` | no |
| 413 | `too_large` | no |
| 415 | `unsupported_format` | no |
| 422 | `decode_failed` | no |
| 502 | `storage_error` | yes |
| 503 | `busy` | yes |
| 504 | `timeout` | yes |
| 500 | `internal` | yes |

Rules worth knowing:

- The job type comes from the file's first bytes, never its name.
- Same `job_id`, profile and prefix give the same output keys; running again
  overwrites them. Use a new prefix per run if you need to keep the old outputs
  until the new ones exist.
- On failure darkroom deletes the outputs it wrote during that request.
- darkroom never copies, moves or deletes the original.
- The bucket and credentials come from configuration, never from the request.

### Authentication

`auth.mode` in the configuration:

- `none`: only behind private networking, such as a Cloudflare Container that
  only your Worker can reach.
- `bearer`: `Authorization: Bearer <secret>`.
- `hmac`: send `X-Darkroom-Timestamp: <unix seconds>` and
  `X-Darkroom-Signature: v1=<hex(HMAC-SHA256(secret, timestamp + "." + raw_body))>`.
  Timestamps more than 300 s off are rejected.

The secret comes from the `DARKROOM_AUTH_SECRET` environment variable (at least
16 bytes).

## Configuration

A TOML file (path in `DARKROOM_CONFIG`; the image ships
[`config/darkroom.toml`](config/darkroom.toml)) plus environment overrides:
any key can be set with `DARKROOM__SECTION__KEY`, for example
`DARKROOM__STORAGE__BUCKET=media` or
`DARKROOM__PATHS__SOURCE_PREFIXES='["uploads/"]'`.

S3 credentials come from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Any
S3-compatible service works: R2, Google Cloud Storage (XML API with HMAC keys),
Backblaze B2, Garage, MinIO, AWS S3. The `filesystem` backend is for tests and
local development.

### Profiles

Built in:

- **`web-photo`**: widths 400, 800, 1600 and 2400 (never enlarged), AVIF and
  JPEG for each, thumbhash.
- **`web-video`**: a `1080p` H.264 rendition (CRF 23, max 6 Mbit/s, AAC 128k,
  `+faststart`, HDR tone-mapped to BT.709), a poster at the photo widths in AVIF
  and JPEG, a 3 s silent 480 px preview loop, thumbhash of the poster.

Define more, or replace these, in the `[profiles]` section: more widths, WebP,
a 720p or 4K rendition, other qualities. See the commented examples in
`config/darkroom.toml`.

## Install

Every release ships the same program two ways:

- **Docker image** for linux/amd64 and linux/arm64, with vips, FFmpeg and
  ExifTool included: `ghcr.io/joanfabregat/darkroom:<version>`.
- **Binary** for Linux (x86_64, aarch64) and macOS (Apple Silicon), attached to
  each [release](https://github.com/joanfabregat/darkroom/releases) with a
  `SHA256SUMS` file. The binary needs the tools installed next to it, for
  example `brew install vips ffmpeg exiftool` or
  `apt install libvips-tools libheif-plugin-libde265 ffmpeg libimage-exiftool-perl`.
  `darkroom doctor` checks them.

The Docker image pins the tool versions; a binary uses whatever is installed,
so its outputs can differ slightly.

## Command line

```sh
darkroom serve                      # the HTTP service (the default)
darkroom process IMG_0001.HEIC      # outputs in IMG_0001.darkroom/, JSON on stdout
darkroom process clip.mov --out web/ --profile web-video
darkroom doctor                     # are vips, ffmpeg, ffprobe and exiftool usable?
```

`process` runs exactly the job the API runs and prints the same JSON response,
with output keys as file names in the output directory. Without `--profile` it
picks `web-photo` or `web-video` from the file. Profiles and limits come from
`--config` or `$DARKROOM_CONFIG`; storage and auth settings are ignored. It
exits with 0 on success and 1 on a job error (with the error JSON on stdout).

With Docker: `docker run --rm -v "$PWD:/w" -w /w ghcr.io/joanfabregat/darkroom process photo.jpg`.

## Running it

```sh
docker build -t darkroom .
docker run --rm -p 8080:8080 \
  --read-only --tmpfs /tmp:size=4g \
  --user 10001:10001 --cap-drop ALL --security-opt no-new-privileges \
  --memory 8g --cpus 2 \
  -e DARKROOM__STORAGE__ENDPOINT=https://s3.example.com \
  -e DARKROOM__STORAGE__BUCKET=media \
  -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY \
  -e DARKROOM__AUTH__MODE=bearer -e DARKROOM_AUTH_SECRET \
  darkroom
```

Deployment examples: [Cloudflare Containers](deploy/cloudflare/) and
[Cloud Run](deploy/cloud-run.md). Sizing target: 2 vCPU and 8 GiB per instance,
one job at a time.

### Running it safely

darkroom decodes files from untrusted sources. Treat every input as hostile:

- Run as a non-root user (the image uses UID 10001) with a **read-only root
  filesystem**; only `/tmp` needs to be writable, ideally a size-limited tmpfs.
- Drop all capabilities and set `no-new-privileges`.
- Set **memory and CPU limits** on the container. darkroom also limits each
  decoder process (`limits.process_memory_bytes`, `limits.process_cpu_s`) and
  each job (`limits.job_timeout_s`), and checks image dimensions before decoding
  (`limits.max_megapixels`).
- Give it **only the network access the storage needs**, and storage credentials
  that can only read the source prefix and write the output prefix.
- Expose it only on a private network, or turn on `bearer`/`hmac` authentication.
- Every decoder runs as a separate process, without a shell. ImageMagick is not
  used.

## Development

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test                                   # unit tests, no external tools
docker build --target test .                 # all tests, with vips, ffmpeg and exiftool
```

## Patents

HEVC (H.265), used by iPhone photos and videos, and H.264 are covered by patent
pools in some countries. darkroom decodes HEVC with libde265/FFmpeg and encodes
H.264 with x264. If you distribute or operate darkroom commercially, check
whether you need patent licences where you operate. AV1 (used for AVIF) is
royalty-free under the AOMedia Patent License.

## Licence

darkroom is under the [MIT licence](LICENSE). The Docker image bundles
third-party software under other licences, including GPL components: see
[THIRD_PARTY.md](THIRD_PARTY.md).
