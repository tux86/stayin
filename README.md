# stayin

[![CI](https://github.com/tux86/stayin/actions/workflows/ci.yml/badge.svg)](https://github.com/tux86/stayin/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tux86/stayin)](https://github.com/tux86/stayin/releases/latest)
[![crates.io](https://img.shields.io/crates/v/stayin)](https://crates.io/crates/stayin)
[![License: MIT](https://img.shields.io/github/license/tux86/stayin)](LICENSE)
![Platforms: Linux and macOS](https://img.shields.io/badge/platforms-Linux%20%7C%20macOS-blue)

**Stay signed in.** A terminal dashboard that keeps your credentials alive: every session that expires, how long it has left, renewed before it runs out.

![stayin: renewing a session, keeping it alive, and signing in from the dashboard](docs/demo.gif)

AWS today: IAM Identity Center (SSO) profiles and `role_arn` chains with MFA. The core knows nothing about AWS, so other things that expire — Kubernetes contexts, other clouds, registry tokens — are a provider away.

> **Status: early.** Run against a real IAM Identity Center portal: signing in, silent renewal, fetching role credentials, `stayin use`, and browsing accounts and roles to add a session. Not yet run for real: chained roles with MFA. If something breaks there, please open an issue (`STAYIN_DEBUG=1` shows the AWS error).

## Try it in ten seconds

No account needed. The demo runs on built-in sample data and never touches the network or your `~/.aws`:

```bash
STAYIN_DEMO=1 stayin
```

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/tux86/stayin/main/install.sh | sh
```

This downloads the binary for your machine (Linux or macOS, x86_64 or arm64) from the [latest release](https://github.com/tux86/stayin/releases/latest), checks its checksum and puts it in `~/.local/bin`. It is one small static binary with no runtime to install. Set `STAYIN_INSTALL_DIR` to install elsewhere.

Or build it from source with [Rust](https://rustup.rs):

```bash
cargo install stayin
```

### Update

```bash
stayin update            # install the latest release
stayin update --check    # only say whether there is one
```

`update` does what the install script does: it downloads the release for your machine, checks its checksum, checks that the new binary runs, and replaces the old one in a single step. stayin never looks for a new version by itself; this command is the only time it contacts GitHub. A dashboard that is open keeps running the old version until you restart it. If you installed with cargo, update with `cargo install stayin`.

The checksum shows a download arrived intact, not who built it. From v0.3.0 on, each archive also carries a signed [build attestation](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations): proof that it was built by this repository's release workflow from the tagged commit. To check one yourself with the [GitHub CLI](https://cli.github.com):

```bash
gh attestation verify stayin-x86_64-unknown-linux-musl.tar.gz --repo tux86/stayin
```

## Use

```bash
stayin                          # the dashboard
stayin ls                       # sessions and what each one needs
stayin login prod               # sign in or renew now
stayin run prod -- terraform plan
stayin use prod                 # this shell now uses prod
eval "$(stayin env prod)"
stayin keep prod                # keep it alive automatically
stayin service install          # keep sessions alive in the background, from login on
```

stayin reads the profiles you already have in `~/.aws/config`. There is nothing to set up.

### Keep sessions alive

Press `space` on a session, or run `stayin keep <session>`. Kept sessions are renewed a few minutes before they expire, and you get a desktop notification when one needs you to sign in.

Something has to be running to do that. An open dashboard does it, and so does `stayin watch` in a terminal you leave open. To have it done all the time, with no terminal:

```bash
stayin service install      # start now, and at every login
stayin service status       # is it running, and is a session waiting for you
stayin service uninstall
```

The service is `stayin watch` handed to the service manager your system already has: systemd's user instance on Linux, launchd on macOS. It has no window. The dashboard works beside it, and a session you keep or drop there is picked up within thirty seconds. `stayin update` restarts it on the new version.

A login that has run out needs you and a browser, which a background service cannot do: it sends the notification and waits for `stayin login <session>`. On a machine with no desktop there is nowhere to show a notification, so look at `stayin service status`.

### Run a command with a session

```bash
stayin run prod -- aws s3 ls
```

The credentials go into that command's environment and nowhere else. A stale `AWS_PROFILE` or session token inherited from your shell is dropped, so it cannot override them. The exit code is the command's.

### Switch the session your shell uses

Add the hook once to `~/.zshrc` or `~/.bashrc`:

```bash
eval "$(stayin init zsh)"    # or: stayin init bash
```

Then:

```bash
stayin use prod
aws s3 ls                    # runs as prod, and so does everything else in this shell
```

`use` signs you in if needed, then points the shell at the session by name (`AWS_PROFILE`) and clears any exported keys that would override it. No secret is copied into the shell, so there is nothing in it to expire: as long as stayin keeps the session alive, the shell keeps working.

### Let your tools fetch credentials themselves

Point a profile at stayin and every AWS SDK, the AWS CLI and Terraform get fresh credentials on demand, including for a chained or MFA-gated role:

```ini
# ~/.aws/config
[profile prod-auto]
credential_process = stayin env prod --json
```

stayin reuses credentials until they are close to expiring, and it never prompts when no terminal is attached: it fails with a message telling you to run `stayin login prod` once.

### Add a session without editing config

Press `n`. stayin asks your SSO portal which accounts and roles you actually have, you pick one and name it, and the profile is appended to `~/.aws/config`. Every other line of that file, comments included, is left as it was.

## What the states mean

| State | Means | What fixes it |
|---|---|---|
| `● valid` | The credentials on disk work right now | nothing |
| `○ expired` | The login is fine; the short-lived credentials are not | `r`, or keep it alive with `space` |
| `▲ needs-login` | The SSO login has run out | `r`, then approve in the browser |
| `▲ needs-code` | A chained role wants an MFA code | `r`, then type the code |
| `✗ error` | The last renewal failed | read the message, then `r` |

Only the last three need you. `expired` is the resting state of a session nobody keeps alive.

## How it differs

Most command-line tools get you credentials when you ask. stayin watches the clock for you, and stays in the terminal.

| Tool | What it does best |
|---|---|
| [aws-vault](https://github.com/ByteNess/aws-vault) | Keeps long-lived IAM keys in the OS keychain and runs a command with temporary credentials |
| [Granted](https://github.com/fwdcloudsec/granted) | Finds and assumes a role fast from the shell, and opens several accounts' consoles side by side in the browser |
| [Leapp](https://github.com/Noovolari/leapp) | A desktop app that manages cloud sessions and rotates their short-lived credentials |
| **stayin** | Shows every session and the time it has left in the terminal, renews the ones you keep before they expire, and tells you when one needs a login |

They can be used together: stayin shares the AWS CLI's login cache and writes standard credentials, so anything that reads `~/.aws` keeps working.

## What it touches

- **Reads** `~/.aws/config` and the AWS CLI's SSO token cache, which it shares, so a login in one counts for the other.
- **Writes** short-lived credentials to `~/.aws/credentials`, readable by you only, and a profile to `~/.aws/config` when you add one.
- **Stores** its own settings in `~/.config/stayin/config.toml`.
- **Talks to** AWS and nothing else. No telemetry, no automatic update check: `stayin update` contacts GitHub, and only when you run it.

## Coming from awssesh

stayin replaces [awssesh](https://github.com/tux86/awssesh). Your kept profiles and settings are picked up on first run, and the old command names still work: `status`, `refresh`, `export` and `exec` are aliases of `ls`, `login`, `env` and `run`.

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

The demo at the top is recorded from the built-in sample data with [VHS](https://github.com/charmbracelet/vhs): `cargo build --release && vhs docs/demo.tape`.

Tests run offline. Everything that talks to AWS sits behind one trait, with a scripted stand-in for tests and a sample world for the demo.

## License

[MIT](LICENSE)
