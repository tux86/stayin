---
name: run
description: Launch stayin and drive its dashboard without a human, to see a change working in the real binary. Use when asked to run, try, demo or screenshot stayin, or to confirm a dashboard or CLI change beyond the tests.
---

# Running stayin

Always use demo mode unless the user asks for their real sessions. Demo mode (`STAYIN_DEMO=1`) uses sample data in a throwaway directory and never touches the network or `~/.aws`.

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build
```

## The command line

```bash
STAYIN_DEMO=1 target/debug/stayin ls
STAYIN_DEMO=1 target/debug/stayin env acme-dev --json
STAYIN_DEMO=1 target/debug/stayin run acme-dev -- sh -c 'echo $AWS_ACCESS_KEY_ID'
```

Each run is a fresh demo world, so state does not carry from one command to the next.

## The dashboard

The dashboard needs a terminal. `scripts/drive.py` gives it one, sends keys, and prints the screen as text:

```bash
STAYIN_DEMO=1 scripts/drive.py 118x24 wait:1 snap:start down down key:r wait:1.5 snap:refreshed key:q -- target/debug/stayin
```

- The first argument is `COLUMNSxROWS`. From 100 columns the details sit beside the list; try 80 as well.
- Steps: `wait:SECONDS`, `snap:LABEL` (print the screen), `key:TEXT` (type characters), and the named keys `enter esc up down left right space backspace`.
- The last line says whether the process exited and with what code. End with `key:q` and expect `exited 0`.
- It needs `uv` (it installs `pyte` on the fly).

## What the demo contains

| Session | State | Good for showing |
|---|---|---|
| `acme-dev`, `acme-staging` | valid, kept alive | the resting dashboard |
| `acme-prod-readonly` | expired | `r` refreshes with no login |
| `acme-prod-admin` | needs-code | MFA: `000000` is rejected, any other six digits work |
| `data-platform` | needs-login | the login screen; it approves itself after about six seconds |
| `ci-deploy` | expired | a role chained from long-lived keys |

`n` opens the add-session wizard with two portals, four accounts and three roles.

## Reporting

Paste the relevant `snap` output. A screen that drew is evidence the code path ran; say which flows you drove and which you did not.
