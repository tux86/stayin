# stayin

A terminal tool that keeps credentials alive: one dashboard for every session that expires, renewed before it runs out. Rust, one static binary. AWS is the first provider; the goal is any credential that expires (Kubernetes contexts, other clouds, registry tokens, credentials for long-running AI agents).

stayin renews sessions. It is not a store for passwords or long-lived secrets, and it must not become one.

It replaces [awssesh](https://github.com/tux86/awssesh) (TypeScript). The old command names stay as aliases.

## Commands

```bash
cargo test                                  # unit tests and tests/cli.rs, all offline
cargo clippy --all-targets -- -D warnings   # CI fails on any warning
cargo fmt                                   # default rustfmt, no config
cargo build --release                       # target/release/stayin
STAYIN_DEMO=1 cargo run                     # the dashboard on sample data, no network
scripts/drive.py 100x24 wait:1 snap:start key:q -- target/debug/stayin   # drive the dashboard without a human
vhs docs/demo.tape                          # re-record docs/demo.gif (the README's demo) after a UI change; needs a release build
```

Run the first three before calling a change done. If cargo is not on PATH: `export PATH="$HOME/.cargo/bin:$PATH"`.

## Layout

```
src/
├── main.rs            # thin: parse arguments, call the library
├── lib.rs
├── app.rs             # providers + settings every entry point starts from; demo mode
├── net.rs             # the HTTPS client every network call uses; URL-free error text
├── os.rs              # clipboard, browser, desktop notifications (best effort)
├── service.rs         # `stayin service`: `watch` under systemd or launchd, behind the System trait
├── update.rs          # `stayin update`: the Releases trait, GitHub, the binary swap
├── core/              # knows no provider
│   ├── session.rs     # Session, Status, Login, Fact
│   ├── provider.rs    # the Provider and AddFlow traits, Material, Acquired
│   ├── keeper.rs      # the keep-alive pass shared by the dashboard and `watch`
│   ├── settings.rs    # ~/.config/stayin/config.toml, awssesh import
│   └── timefmt.rs
├── providers/
│   ├── mod.rs         # all(): the list of providers
│   └── aws/           # everything AWS, nothing else knows these details
│       ├── api.rs     # the Api trait: every network call
│       ├── http.rs    # the real Api (ureq, no SDK); parsers are pure
│       ├── sigv4.rs   # request signing for STS
│       ├── sso.rs     # token cache, device login, role credentials
│       ├── assume.rs  # sts:AssumeRole, MFA
│       ├── resolve.rs # ensure / refresh through source_profile chains
│       ├── provider.rs# AWS as a Provider
│       ├── add.rs     # add a profile from the SSO portal (AddFlow)
│       ├── demo.rs    # sample world and an Api that answers from memory
│       └── testing.rs # FakeApi for tests
├── cli/               # args.rs, commands.rs, obtain.rs (prompting flow)
└── tui/               # model.rs (state + update), view.rs (draw), runtime.rs (loop, effects)
tests/cli.rs           # the binary end to end, in demo mode
```

## Rules that keep this maintainable

- **Dependencies point one way.** `core` never imports a provider. A provider never imports `cli` or `tui`. `cli` and `tui` reach providers only through the `Provider` trait. A new provider is a new directory under `providers/` and one line in `providers::all()`; if it needs a change in `tui/`, the trait is missing something, so extend the trait.
- **The network lives behind a trait.** In AWS that is `Api`. Logic takes `&dyn Api` and paths as arguments, so tests use `FakeApi` and a temp directory. Never read `HOME` or the clock deep in the code: pass `AwsPaths` and `now`.
- **The dashboard is a state machine.** `Model::update(msg)` returns effects and does no I/O; `view::draw` only reads the model; `runtime` owns the terminal and runs effects on worker threads. Behaviour is tested by feeding messages to the model, rendering by drawing to a `TestBackend`.
- **stdout is for machines.** `stayin env` and `stayin use` output is evaluated by shells, and `env --json` is read by `credential_process`. Prompts, device codes and errors go to stderr. With no terminal on stdin, never prompt: fail and say to run `stayin login <session>`.
- **Files under `~/.aws` are hand-maintained by their owner.** Edits go through `ini::upsert`, which leaves every unrelated line untouched, and `ini::write_private` (atomic, mode 0600).
- **Trust is the product.** No network call except to providers, and to GitHub when the user runs `stayin update` (`update.rs`, nowhere else). No telemetry, no automatic update check. Keep dependencies few; no AWS SDK, no async runtime.
- **No `unsafe`** (forbidden in Cargo.toml).
- KISS and DRY: one function per job, shared by the CLI and the dashboard (see `core/keeper.rs`). Do not add an abstraction for a second case that does not exist yet.

## Tests

Every module carries its unit tests. Test names are sentences that state the behaviour. When a test needs AWS, script `FakeApi`; when it needs files, use `tempfile` and `AwsPaths::under`. A change to the dashboard needs a model test, and a view test if it changes what is drawn. Use the `run` skill to check the real binary.

## Verified against real AWS, and not

Verified on a real Identity Center portal (2026-12-15): the device login, one login serving several `[sso-session]` blocks of the same portal, the role-credential fetch, and AWS accepting the result. Request signing was checked against the real STS. An ended portal session answers a refresh grant with `InvalidRequestException`; that came from this test, not from documentation.

Verified on the same portal (2026-12-16): a silent refresh-token renewal the day after the login (with no terminal attached, one renewal rewrote the cache of all five sibling `[sso-session]` blocks), the account and role listings of the add flow (browsed, nothing saved), `stayin use` through the zsh hook, and the console sign-in token request being accepted.

Verified against the real services after the move to ureq 3 (2026-12-16), without a portal session: the OIDC client registration, an OAuth error and a header-named error being read from 4xx answers, and STS accepting a signed request (it answered `AccessDenied` for a role that does not exist, and `SignatureDoesNotMatch` for a wrong secret). The SSO portal calls that need a login were not replayed on ureq 3.

Verified on a real machine (2026-12-16): `stayin update` replacing a 0.2.0 binary from the published release, the release archives' attestation, and `stayin service` installing, restarting and removing a systemd user unit on Linux.

Still exercised only against scripted answers: the launchd half of `stayin service` (written from the documentation, never run on a Mac), saving a session at the end of the add flow, a successful AssumeRole (with and without MFA), and the console URL actually signing a browser in. CI builds and tests on Linux and macOS x86_64; the arm64 binaries are cross-built and not run.

## Publishing

The repository is public and a `v*` tag publishes a release with binaries. The release notes are written from the commit messages since the previous tag (`cliff.toml`): `feat`, `fix`, `perf` and `docs` commits appear in them, so their first line is read by users. The same tag publishes the crate to crates.io, last, through Trusted Publishing: no token is stored, crates.io trusts `release.yml` of this repository. A version on crates.io cannot be removed, so a tag is final. Pushing and tagging each need the owner's explicit go-ahead. Commit only when asked. Commit messages follow Conventional Commits.
