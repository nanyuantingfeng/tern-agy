# agyx

Rust frontend (`tern-sdk` + `agent-client-protocol`). ACP v1 connects to the official `agy acp --sandbox` subprocess; Tern Surface Protocol draws the native UI. Read README.md for the trust boundary and commands.

Keep authentication, tools and Google traffic inside the official CLI. Advertise only implemented ACP capabilities. Permission choices must use server-provided IDs; cancellation and shutdown resolve pending requests as cancelled. Existing Antigravity permission rules still apply. Requesting `--sandbox` does not establish that OS containment is available.

Use Tern semantic kinds and theme tokens, not a second style system. Native chat should remain usable by keyboard. Other terminals delegate to the official UI.

## Active project skills

Read the matching skill before the corresponding work. Paths refer to the local skills library; do not download skills automatically.

- UI changes: `~/.skills-library/catalog/antislop/SKILL.md`, then `~/.skills-library/catalog/antislop-ui/SKILL.md`. Current project mode: during development. Direction: native Tern agent conversation, visible tool activity and explicit approval; ENERGY 1 / RHYTHM 2 / MOTION 1.
- Rust and subprocess changes: `~/.skills-library/catalog/clean-code/SKILL.md`.
- Bug investigation: `~/.skills-library/catalog/systematic-debugging/SKILL.md`.
- Pre-completion review: `~/.skills-library/catalog/code-reviewer/SKILL.md`.

Verify with `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `cargo build --release`. Native UI work also needs a real Tern surface check. Keep credentials, transcripts, recordings and screenshots out of commits.
