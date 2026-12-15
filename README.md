# stayin

**Stay signed in.** A terminal dashboard that keeps your credentials alive: every session that expires, how long it has left, renewed before it runs out.

```
 stayin  v0.1.0                    7 sessions · 2 kept alive · 2 need attention

 ╭ Sessions ──────────────────────────────────────────────────────────────────╮
 │    SESSION             STATUS                    LEFT      ACCOUNT         │
 │ ⟳  acme-dev            ● valid         ███████░  51m       111111111111    │
 │ ⟳  acme-staging        ● valid         ██░░░░░░  8m        222222222222    │
 │    acme-prod-readonly  ○ expired       ░░░░░░░░  —         333333333333    │
 │    acme-prod-admin     ▲ needs-code    ░░░░░░░░  —         333333333333    │
 │    sandbox             ● valid         █████░░░  30m       444444444444    │
 │    data-platform       ▲ needs-login   ░░░░░░░░  —         555555555555    │
 ╰────────────────────────────────────────────────────────────────────────────╯
 ↑↓ move  r refresh  space keep  c copy  o console  n new  / filter  ? help  q quit
```

AWS today: IAM Identity Center (SSO) profiles and `role_arn` chains with MFA. The core knows nothing about AWS, so other things that expire — Kubernetes contexts, other clouds, registry tokens — are a provider away.

> **Status: early.** Signing in through IAM Identity Center and fetching role credentials work against a real portal, and the credentials are accepted by AWS. Not yet run for real: silent token renewal, adding a profile from the portal, chained roles with MFA, and opening the console. If something breaks there, please open an issue (`STAYIN_DEBUG=1` shows the AWS error).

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
cargo install --git https://github.com/tux86/stayin
```

## Use

```bash
stayin                          # the dashboard
stayin ls                       # sessions and what each one needs
stayin login prod               # sign in or renew now
stayin run prod -- terraform plan
eval "$(stayin env prod)"
stayin keep prod                # keep it alive automatically
stayin watch                    # keep sessions alive without the dashboard
```

stayin reads the profiles you already have in `~/.aws/config`. There is nothing to set up.

### Keep sessions alive

Press `space` on a session, or run `stayin keep <session>`. While the dashboard or `stayin watch` is running, kept sessions are renewed a few minutes before they expire, and you get a desktop notification when one needs you to sign in.

### Run a command with a session

```bash
stayin run prod -- aws s3 ls
```

The credentials go into that command's environment and nowhere else. A stale `AWS_PROFILE` or session token inherited from your shell is dropped, so it cannot override them. The exit code is the command's.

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

## What it touches

- **Reads** `~/.aws/config` and the AWS CLI's SSO token cache, which it shares, so a login in one counts for the other.
- **Writes** short-lived credentials to `~/.aws/credentials`, readable by you only, and a profile to `~/.aws/config` when you add one.
- **Stores** its own settings in `~/.config/stayin/config.toml`.
- **Talks to** AWS and nothing else. No telemetry, no update check.

## Coming from awssesh

stayin replaces [awssesh](https://github.com/tux86/awssesh). Your kept profiles and settings are picked up on first run, and the old command names still work: `status`, `refresh`, `export` and `exec` are aliases of `ls`, `login`, `env` and `run`.

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

Tests run offline. Everything that talks to AWS sits behind one trait, with a scripted stand-in for tests and a sample world for the demo.

## License

[MIT](LICENSE)
