## Summary
What does this pull request change and why?

## Verification
- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets --features gui -- -D warnings`
- [ ] `cargo test --release`
- [ ] `cargo build --release --bin cadvren` and `cargo check --features gui --bin cadvren-studio`

## Checklist
- [ ] No network calls, telemetry, GPU-only code, or GPL/rANS dependencies introduced
- [ ] Updated documentation / `docs/FORMAT.md` if behavior or container format changed
- [ ] Added or updated tests for the change
- [ ] No large binaries, generated videos, or local machine paths included
