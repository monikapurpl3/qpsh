# Code signing policy

**Releases of qpsh aren't signed yet.** The plan is free code signing provided by
[SignPath.io](https://about.signpath.io), certificate by [SignPath
Foundation](https://signpath.org). This page says what will hold then, and what
holds already.

## What is signed

* Only `qpsh.exe`, and only one that GitHub built from this repository, with
  [`release.yml`](../.github/workflows/release.yml). Nobody's own build is signed.
* Its product name is `qpsh` and its version that of the release.
  [`signpath.xml`](../packaging/signpath.xml) has the rules.
* It contains the C sources of zstd and liblzma, unchanged, and no other foreign code
  but Rust's standard library. `THIRD-PARTY.txt` in each release has their licences.

Until then, `SHA256SUMS` has the checksum of each release, and
`gh attestation verify FILE --repo monikapurpl3/qpsh` shows the commit and the
workflow that made it.

## Who

| | |
|---|---|
| Committers and reviewers | [monikapurpl3](https://github.com/monikapurpl3) |
| Approvers of a signature | [monikapurpl3](https://github.com/monikapurpl3) |

Changes from anyone else come as pull requests and are reviewed before they are merged.
Each release is approved by hand before it's signed. Both accounts, on GitHub and on
SignPath, have to use multi-factor authentication.

## Privacy

This program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it, with one
exception: when a script needs `perl` and there is none, qpsh downloads it once from
conda-forge and says so. `QPSH_AUTO_PERL=0` turns that off.

`organic`, the library manager, downloads what you ask it for from others, who
see your IP address, as with any download. Depending on the library these are
[Anaconda](https://www.anaconda.com/legal) (conda-forge's packages),
[GitHub](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement),
[ConanCenter](https://jfrog.com/privacy-policy/), [Homebrew](https://docs.brew.sh/Analytics),
[Debian](https://www.debian.org/legal/privacy) and the site of the library itself.
qpsh sends no usage data to anyone.

## What it changes on your PC

`qpsh.exe --install` copies qpsh to `%USERPROFILE%\.qpsh\bin`. It doesn't change your
`PATH` or the registry. To remove it, delete that folder and what
[Security](https://github.com/monikapurpl3/qpsh/wiki/Security#qpsh-itself) lists.

## Something wrong?

If a signed file isn't what this page says, please open an
[issue](https://github.com/monikapurpl3/qpsh/issues), or write to SignPath:
support@signpath.io.
