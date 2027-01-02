<p align="center"><img src=".github/readme/banner.svg" alt="eos-redoxfs: The filesystem of E-OS" width="100%"></p>

![fork of: redox-os/redoxfs](.github/readme/fork.svg) ![license: MIT](.github/readme/license.svg) ![branch: master](.github/readme/branch.svg)

[**E-OS**](https://gitlab.com/E-ForgeDev/e-os) · [**Upstream**](https://gitlab.redox-os.org/redox-os/redoxfs) · [**Polski**](README.pl.md)

A copy-on-write filesystem with optional encryption of the whole disk.

## Place in the system

```text
disk driver → eos-redoxfs → files
```

## What we changed and why

| Area | Change | Why |
|---|---|---|
| Power cuts | Writes are ordered with a disk flush, and several changes share one | The disk stays consistent, without a large slowdown |
| Directories | Splitting a large directory keeps every entry | Files do not disappear |
| Truncation | The removed part is cleared and its space is freed | Old data does not come back |
| Encryption | AES-XTS uses the processor instructions on aarch64 | An encrypted disk is faster |

These are the main ones. Everything we added is in the [history of `master`](https://gitlab.com/E-ForgeDev/eos-redoxfs/-/commits/master).

## Build

The main repository builds it as part of the system, from [`recipes/core/redoxfs/recipe.toml`](https://gitlab.com/E-ForgeDev/e-os/-/blob/main/recipes/core/redoxfs/recipe.toml):

```sh
git clone https://gitlab.com/E-ForgeDev/e-os.git && cd e-os
bash scripts/eos-build.sh x86_64
```

---

[Report a vulnerability](https://gitlab.com/E-ForgeDev/e-os/-/blob/main/SECURITY.md) · MIT, as upstream · Developed on GitLab, copied to GitHub
