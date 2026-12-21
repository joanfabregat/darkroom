<p align="center"><img src="docs/logo.svg" alt="darkroom logo: a red safelight" width="120"></p>

# darkroom

[![CI](https://github.com/joanfabregat/darkroom/actions/workflows/ci.yml/badge.svg)](https://github.com/joanfabregat/darkroom/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/joanfabregat/darkroom?include_prereleases&sort=semver)](https://github.com/joanfabregat/darkroom/releases)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg?logo=rust)](https://www.rust-lang.org)
[![Docker](https://img.shields.io/badge/docker-linux%2Famd64-2496ED.svg?logo=docker&logoColor=white)](Dockerfile)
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
  metadata, plus a [thumbhash](https://evanw.github.io/thumbhash/) placeholder
  and a focal point for cropping.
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
size), the metadata, and a `placeholder` for the photo or the video's poster:

```json
"placeholder": {
  "thumbhash": "3OcRJYB4d3h/iIeHeEh3eIhw+j3A",
  "focal_point": { "x": 0.42, "y": 0.31, "source": "attention" }
}
```

`focal_point` says where the subject is, so a crop to another aspect ratio (a
square tile, for example) can aim at it, such as with CSS
`object-position: 42% 31%`. `x` and `y` are fractions of the upright image from
its top-left corner. `source` is `attention` when libvips' attention analysis
found the point, and `center` (0.5, 0.5) when it found nothing, as in a flat
image.

Errors have a stable `code` and a `retryable` flag:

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
  Timestamps more than 300 s off are rejected (`auth.hmac_tolerance_s`). A signed
  request can be replayed within that window; replaying it runs the same job
  again, so keep the transport encrypted.

The secret comes from the `DARKROOM_AUTH_SECRET` environment variable (at least
16 bytes); darkroom refuses to start without one when authentication is on.
`/healthz` stays open in every mode and reveals the darkroom and tool versions.

## Configuration

A TOML file (path in `DARKROOM_CONFIG`; the image ships
[`config/darkroom.toml`](config/darkroom.toml)) plus environment overrides:
any key can be set with `DARKROOM__SECTION__KEY`, for example
`DARKROOM__STORAGE__BUCKET=media` or
`DARKROOM__PATHS__SOURCE_PREFIXES='["uploads/"]'`.

S3 credentials come from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Any
S3-compatible service works: R2, Google Cloud Storage (XML API with HMAC keys),
Backblaze B2, Garage, AWS S3. The `filesystem` backend is for tests and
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

## Image

darkroom ships only as a Docker image (linux/amd64), with libvips, FFmpeg and
ExifTool included. Every release is published as
`ghcr.io/joanfabregat/darkroom:<version>` and on Docker Hub as
`joanfabregat/darkroom:<version>`; `latest` follows the latest stable release.

## Running it

Replace `VERSION` with a tag from the
[releases](https://github.com/joanfabregat/darkroom/releases).

```sh
docker run --rm -p 8080:8080 \
  --read-only --tmpfs /tmp:size=4g \
  --user 10001:10001 --cap-drop ALL --security-opt no-new-privileges \
  --memory 8g --cpus 2 \
  -e DARKROOM__STORAGE__ENDPOINT=https://s3.example.com \
  -e DARKROOM__STORAGE__BUCKET=media \
  -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY \
  -e DARKROOM__AUTH__MODE=bearer -e DARKROOM_AUTH_SECRET \
  joanfabregat/darkroom:VERSION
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
  Put it behind a load balancer or proxy (Cloud Run and Cloudflare already are):
  darkroom bounds the request body (`server.max_body_bytes`,
  `server.body_timeout_s`) but has no timeout for slow request headers.

What darkroom does with each input:

- It identifies the file from its first bytes and only hands known photo and
  video formats to a tool. RAW, SVG, playlists and other text formats are
  rejected.
- Every decoder runs as a separate process, without a shell, with a clean
  environment, a wall-clock timeout, memory and CPU limits, no core dumps, and
  a cap on how much output it may print. ImageMagick is not used.
- libvips only gets its fuzzed loaders (`VIPS_BLOCK_UNTRUSTED`). FFmpeg may only
  read local files (`-protocol_whitelist file`) through an allow-list of
  demuxers, so a crafted file cannot make it open URLs, playlists or other
  files. Encodes stop at `limits.max_video_duration_s`, whatever the file
  claims about its own length.
- Each job works in its own private directory, which is deleted when the job
  ends, even when it fails. Outputs keep no metadata except the colour profile.

## Development

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test                                   # unit tests, no external tools
docker build --target test .                 # all tests, with vips, ffmpeg and exiftool
docker build -t darkroom .                   # the image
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
