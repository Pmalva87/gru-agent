## Summary

<!-- What does this change and why? Link related issues. -->

## Checklist

- [ ] `cargo fmt --all --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `cargo test --workspace --locked` passes
- [ ] New or changed behaviour has meaningful tests; coverage floors are not lowered without justification
- [ ] `cargo run --locked -p gru-cli -- schema --check` passes (if schemas changed, they were regenerated with `schema --write`)
- [ ] `cargo run --locked -p gru-cli -- validate examples` passes
- [ ] `cargo deny check` passes
- [ ] Spec or semantics changes update `docs/spec-format.md` and add/update an ADR
- [ ] No secrets, credentials or private prompt/repository contents are included
- [ ] Commits are signed off (`git commit -s`, DCO)
- [ ] Tested on Windows as well as Linux for platform-sensitive changes

## Notes for reviewers

<!-- Risks, follow-ups, alternatives considered. -->
