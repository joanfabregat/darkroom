# Third-party components

darkroom's own code is under the MIT licence (see `LICENSE`). The Docker image
also bundles programs and libraries under other licences. They are installed as
unmodified Debian packages and run as separate programs; darkroom does not link
them.

| Component | Used for | Licence |
|---|---|---|
| [libvips](https://www.libvips.org/) (`libvips-tools`) | Decoding, resizing, colour management, encoding | LGPL-2.1-or-later |
| [libheif](https://github.com/strukturag/libheif) | HEIC/HEIF and AVIF through libvips | LGPL-3.0-or-later (plugins: see below) |
| [libde265](https://github.com/strukturag/libde265) | HEVC decoding for HEIC | LGPL-3.0-or-later |
| [libaom](https://aomedia.googlesource.com/aom/) | AV1 encoding for AVIF | BSD-2-Clause + AOMedia Patent License 1.0 |
| [dav1d](https://code.videolan.org/videolan/dav1d) | AV1 decoding for AVIF inputs | BSD-2-Clause |
| [FFmpeg](https://ffmpeg.org/) | Video probing, decoding, tone mapping, encoding | **GPL-2.0-or-later** as built by Debian (enables GPL parts such as x264 and x265) |
| [x264](https://www.videolan.org/developers/x264.html) | H.264 encoding | **GPL-2.0-or-later** |
| [x265](https://www.x265.org/) | Linked by Debian's FFmpeg build (not used by darkroom) | **GPL-2.0-or-later** |
| [zimg](https://github.com/sekrit-twc/zimg) | `zscale` colour conversion for HDR tone mapping | WTFPL |
| [ExifTool](https://exiftool.org/) | Metadata extraction | Artistic-1.0 or GPL-1.0-or-later (same terms as Perl) |
| [Perl](https://www.perl.org/) | Runs ExifTool | Artistic-1.0 or GPL-1.0-or-later |
| [tini](https://github.com/krallin/tini) | Init process (signal forwarding, zombie reaping) | MIT |
| Debian base system | Runtime libraries | Various free licences, see `/usr/share/doc/*/copyright` in the image |

Each package's full copyright notice is in the image under
`/usr/share/doc/<package>/copyright`.

## Source code

Publishing the image distributes GPL-licensed binaries (FFmpeg, x264, x265, Perl),
so their source code must be available to anyone who gets the image. All of it
comes from Debian:

- Every package's source is on <https://sources.debian.org/> and can be fetched
  with `apt-get source <package>`.
- The exact versions in a given image are listed by
  `docker run --rm --entrypoint dpkg-query <image> -W`; any past version is on
  <https://snapshot.debian.org/>.

Whoever publishes the image should keep a copy of the matching source packages
(for example as release assets) for at least three years, as GPL-2.0 section 3
requires, rather than relying only on Debian's mirrors.

## Rust crates

The Rust dependencies are listed in `Cargo.lock`. `cargo deny check licenses`
(run in CI, configured in `deny.toml`) allows only permissive licences for them.

## Time-zone boundaries

To work out a photo's UTC offset from its GPS position, darkroom embeds time-zone
boundary data from the [`tzf-rel`](https://github.com/ringsaturn/tzf-rel) crate,
derived from [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder),
which uses data © OpenStreetMap contributors, available under the
[Open Database License (ODbL-1.0)](https://opendatacommons.org/licenses/odbl/1-0/).
The time-zone rules come from the IANA Time Zone Database (public domain),
bundled by the `jiff` crate.
