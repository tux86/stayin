# Security

stayin handles credentials, so a flaw in it matters. Please report one privately, not in a public issue.

## Reporting a vulnerability

Use [Report a vulnerability](https://github.com/tux86/stayin/security/advisories/new) on GitHub. It opens a private conversation with the maintainer. Say what you found, how to reproduce it and which version you ran (`stayin --version`).

You will get an answer within a week. A fix is released before the details are made public, and you are credited unless you ask not to be.

## What is in scope

- Credentials or tokens ending up where they should not: in output, logs, error messages, the clipboard, or a file readable by others.
- A network call to anything other than the provider of a session, or GitHub during `stayin update`.
- `stayin update` or `install.sh` installing something other than the published release.

Only the latest release is supported.

## Checking a release

Each release archive carries a checksum and, from v0.3.0 on, a signed build attestation:

```bash
gh attestation verify stayin-x86_64-unknown-linux-musl.tar.gz --repo tux86/stayin
```
