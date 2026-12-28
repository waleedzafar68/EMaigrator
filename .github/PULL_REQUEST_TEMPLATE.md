<!-- Thank you for helping. Hosted-only concerns do not belong here: billing and plan limits, organizations with
     several workspaces, branded sign-in. See docs/CONTRIBUTING.md. -->

## What & why

<!-- What does this change do, and why? Link any related issue: "Closes #123". -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Refactor / tech-debt
- [ ] Docs
- [ ] CI / build

## Checklist

- [ ] Conventional Commit messages (`fix:` / `feat:` / `docs:` …)
- [ ] Added/updated tests
- [ ] `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked` passes (warnings are errors)
- [ ] The tests that this change can break pass: `cargo nextest run -p <crate> --locked`, with `TEST_DATABASE_URL` set
- [ ] `npm --prefix web run test -- --run` + `npm --prefix web run build` pass (for web changes)
- [ ] No message bodies/attachments persisted; no hosted-only concerns added
- [ ] Docs updated if behavior or setup changed

## Notes for reviewers

<!-- Anything specific you want eyes on, trade-offs, follow-ups. -->
