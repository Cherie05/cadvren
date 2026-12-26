# Security Policy

## Supported Versions

Only the latest release (`0.1.1`) on the main branch receives security fixes.

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities.

Report vulnerabilities privately through GitHub Security Advisories at:
https://github.com/Cherie05/cadvren/security/advisories/new

Include:
- Affected command or module (e.g., CVR decoder, FFmpeg subprocess handling, Studio UI)
- Minimal reproduction steps or malformed input characteristics (avoid attaching private media)
- Observed behavior and expected behavior
- OS, CPU architecture, Rust version, and FFmpeg version (if applicable)

## Security Scope

Relevant risks include memory safety / undefined behavior in `unsafe` SIMD or worker-pool code, out-of-bounds or excessive allocation when parsing untrusted `.cvr` or `.y4m` inputs, argument/protocol injection into external `ffmpeg`/`ffprobe`/`ffplay` subprocesses, and unsafe temporary file handling.
