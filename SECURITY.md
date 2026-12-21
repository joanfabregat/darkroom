# Security policy

darkroom decodes files from untrusted sources, so security reports are welcome.

## Reporting a vulnerability

Please report it privately, through
[GitHub's private vulnerability reporting](https://github.com/joanfabregat/darkroom/security/advisories/new).
Do not open a public issue for it.

Include the darkroom version (or image tag), what an attacker can do, and how to
reproduce it. A sample file that triggers the problem helps a lot.

You should get a first answer within a week. Once a fix is released, the advisory is
published with credit to you, unless you would rather stay anonymous.

## Supported versions

Only the latest release gets security fixes.

## Scope

In scope: the darkroom service and its Docker image, including how it runs the
bundled tools (vips, ffmpeg, exiftool) on untrusted input.

A vulnerability in one of those tools themselves is best reported to its own project
first. Tell us too, so the image can be updated.
