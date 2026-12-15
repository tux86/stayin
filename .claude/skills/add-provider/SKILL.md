---
name: add-provider
description: Add a new provider to stayin (Kubernetes, GCP, Azure, a registry, Vault…) so its sessions appear in the dashboard and CLI. Use when asked to support a new kind of credential or session.
---

# Adding a provider

A provider is one directory under `src/providers/` that implements `core::provider::Provider`. Nothing in `core/`, `cli/` or `tui/` should change. If it seems to need to, the trait is missing something: extend the trait with a defaulted method and say so.

Read `src/core/provider.rs` and `src/providers/aws/provider.rs` first. AWS is the worked example.

## Before writing code

Answer these, from the tool's documentation and not from memory:

1. Where do its sessions live on disk, and in what format? Which other tools read and write those files?
2. What expires, when, and how is it renewed? Is there a silent renewal (refresh token) as well as an interactive login?
3. What does a command need in its environment to use the session? Which inherited variables would override or break that?
4. Can the provider's own CLI do the renewal? Calling it is acceptable when the protocol is not documented, but say so in the module docs.

If the answer to 2 is "it never expires", it is not a session and does not belong in stayin.

## Steps

1. Create `src/providers/<id>/mod.rs`. `<id>` is short, lowercase and stable: it is the prefix users type (`gcp:prod`) and what settings store.
2. Put every network or subprocess call behind one trait in `api.rs`, as AWS does, with the real implementation separate from the parsers. Logic takes that trait, the paths and `now` as arguments.
3. Implement `Provider`:
   - `sessions(now)` reads disk only. No network: it runs on every redraw cycle.
   - `acquire(name, mode, codes, now)` returns `Ready(Material)`, `NeedsLogin`, `NeedsCode` or `Failed`. `Mode::Ensure` reuses credentials that are still good.
   - `begin_login` returns what to show and a closure that waits for approval and honours cancellation.
   - Override `inherits` to drop stale environment variables. Override `helper_output`, `console_url` and `add_flow` only if the provider has such a thing.
4. Add it to `providers::all()` in `src/providers/mod.rs`.
5. Add a demo world and a scripted fake, so the provider runs offline in tests and under `STAYIN_DEMO`.

## Status mapping

Use the statuses for what they mean, so the dashboard's advice stays true:

- `Valid`: usable right now.
- `Expired`: renewable with no human. Never use it for something that needs a browser.
- `NeedsLogin`, `NeedsCode`: a human must act.
- `Error`: set by the keep-alive pass, not by `sessions`.

## Done means

- `cargo test`, `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` pass.
- Unit tests cover the file parsing, the renewal logic and every failure classification, all offline.
- `stayin ls` lists the new sessions next to the AWS ones, and names are qualified (`aws:prod`, `gcp:prod`) only when two providers share one.
- The `run` skill shows it in the dashboard.
- README and AGENTS.md say what is supported and, plainly, what was not verified against the real service.
