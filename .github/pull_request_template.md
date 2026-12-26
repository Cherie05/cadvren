## Summary
What does this pull request change and why?

## Verification
Automated CI is not configured; run locally and note your OS/architecture below.

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets --features gui -- -D warnings`
- [ ] `cargo test --release`
- [ ] `cargo test --release --features gui --bin cadvren-studio`
- [ ] `cargo build --release --all-targets --features gui`

## Checklist
- [ ] No network calls, telemetry, GPU-only code, or GPL/rANS dependencies introduced
- [ ] Updated documentation / `docs/FORMAT.md` if behavior or container format changed
- [ ] Added or updated tests for the change
- [ ] No large binaries, generated videos, or local machine paths included
