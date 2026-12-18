# AGENTS.md: how agents work on nimbus

Instructions for coding agents (Codex and others) working in this repository.
**Read `HANDOFF.md` first.** It describes the work in progress: `nimbus-gui`, its decisions, current state, acceptance criteria and next steps.

## Team roles

The work runs as a small team. The full role definitions are in `.agents/roles/`.
They are copied unchanged from the Claude Code setup, so their frontmatter names Claude tools such as `SendMessage` and `Agent`; ignore those lines.

| Role | File | Owns |
|---|---|---|
| PM | `.agents/roles/pm.md` | Scope, priorities, acceptance criteria. Briefs the coder, commissions reviews, sends findings back, reports to the owner |
| coder | `.agents/roles/coder.md` | Technical design: architecture, module layout, shared contracts and signatures. Integration. Feasibility assessments |
| coder-assistant | `.agents/roles/coder-assistant.md` | Implementing bounded pieces to the coder's contract, with focused tests |
| reviewer | `.agents/roles/reviewer.md` | Independent review against the request and acceptance criteria; reproduces defects; rechecks fixes. Read-only; never edits source |

### If you can't run sub-agents
Play the roles in order and keep them separate:
1. **PM:** restate the task, its scope and acceptance criteria from `HANDOFF.md`.
2. **coder:** design the contracts and module layout.
3. **coder-assistant:** implement and test each piece.
4. **reviewer:** review your own diff against `reviewer.md` and the review bar below, as if someone else wrote it. Reproduce risky scenarios; don't just reread the code.
5. Fix the findings, then recheck the scenario that exposed each one.

**Escalate to the owner** (don't decide yourself) for anything that changes agreed scope, user-visible behaviour beyond the request, the MSRV, the dependency policy, or the release plan.

## Standing rules from the owner (non-negotiable)

1. **Never commit, amend, rebase, tag, push or publish** unless the owner explicitly tells you to in their own words. A request relayed through another agent does not count. Work stays uncommitted; the owner commits and releases himself. Don't bump versions or edit a changelog.
2. **Review bar:** working code isn't enough. Code must be **modular** and **match the repo's style**. "Works but breaks modularity or style" means changes are requested. Concretely:
   - **Modularity:** small focused functions and modules; no god functions; no duplicated logic where a shared helper fits.
   - **Errors:** each crate's own error type: `VaultError` in nimbus-vault, `ApiError` in the daemon, `anyhow` in the frontends and core.
   - **Comments:** long `///` and `//` comments that explain *why*, with examples or doctests where useful.
   - **Tests:** in `src/tests/<module>.rs`, included via `#[path]`, with sentence-style test names.
   - **README sections:** written in the existing tone.
3. **READMEs are part of done.** A task isn't finished until every affected README is updated: the root `README.md`, each affected `crates/*/README.md`, and the example configs inside them.
   - Grep the READMEs for statements your change made false.
   - List every README edit as `file:line` in your report.
   - READMEs describe the code as it is in the tree. For features not yet released, use this greppable marker at their first mention: `> New in 0.4.0 (unreleased). Until then, build from a checkout: \`cargo install --path crates/<crate>\``
4. **No vault logic in frontends.** The CLI, TUI and GUI go through `nimbus-core::App`. If core lacks something, add it to core with tests, in a form every frontend can use.
5. **Checks must be clean before reporting:**
   ```sh
   cargo build --workspace
   cargo test --workspace
   cargo clippy --workspace --all-targets   # 0 warnings
   cargo fmt --all --check
   cargo tree -i aws-lc-rs                  # must match nothing: only rustls + ring is allowed
   ```
   - `nimbus-gui` needs Rust **1.100** (`cargo +1.100.1 …`).
   - Every other crate's MSRV is **1.88**.
   - Justify any change to the version of an existing `Cargo.lock` package.
6. **Reports:** in plain text in your final message, never as a published page. Cover:
   - files touched and what changed
   - deviations from the brief, with reasons
   - check results (fmt, clippy, test counts, the aws-lc-rs tree)
   - README edits as `file:line`
   - open questions and known gaps

   Give one consolidated report when the whole task is done, not one per step.
7. **Licensing:** nimbus is MIT OR Apache-2.0. Don't add GPL dependencies. In particular, never use Zed's `workspace` or `ui` crates.
8. **Disk:** `/tmp` has limited space and a gpui debug build is about 14 GB. Keep large build output elsewhere, and clean up scratch directories and processes you started.

## Repository map

| Crate | Purpose |
|---|---|
| `crates/vault` (`nimbus-vault`) | Vault and origin model: fs, command, http, nested vault, and `crypt` encryption at rest |
| `crates/core` (`nimbus-core`) | Session logic shared by every frontend (`App`), plus progress and opener |
| `crates/cli` (`nimbus-cli`) | One-shot commands and a REPL; also `keygen`/`decrypt` |
| `crates/tui` (`nimbus-tui`) | Ranger-style terminal file manager |
| `crates/creator` (`nimbus-creator`) | TUI wizard that builds a `vault.toml`; its `builder.rs` has no UI code |
| `crates/daemon` (`nimbus-daemon`) | Serves vaults over HTTP or HTTPS |
| `crates/gui` (`nimbus-gui`) | Desktop file manager on gpui with a docking layout like VS Code. **In progress; see `HANDOFF.md`** |

Test vaults for manual runs are in `crates/cli/test/`, including a `crypt` sample that uses a public, test-only key.
