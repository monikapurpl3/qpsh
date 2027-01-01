# How releases are built, and signing

**Releases of qpsh aren't signed.** A certificate that Windows trusts costs money every year.
[SignPath Foundation](https://signpath.org) signs open source for free, but only projects that
are better known than qpsh is now (we asked in December 2026), so we'll ask again some day.

What you can check today: `SHA256SUMS` has the checksum of each release, and
`gh attestation verify FILE --repo monikapurpl3/qpsh` shows that GitHub built it, from which
commit and with which workflow. Or [build it
yourself](https://github.com/monikapurpl3/qpsh/wiki/Installing#building-it-yourself).

## What would be signed

* Only `qpsh.exe`, and only one that GitHub built from this repository, with
  [`release.yml`](../.github/workflows/release.yml). Nobody's own build is signed.
* Its product name is `qpsh` and its version that of the release.
  [`signpath.xml`](../packaging/signpath.xml) has the rules.
* It contains the C sources of zstd and liblzma, unchanged, and no other foreign code
  but Rust's standard library. `THIRD-PARTY.txt` in each release has their licences.

## Who

| | |
|---|---|
| Committers and reviewers | [monikapurpl3](https://github.com/monikapurpl3) |
| Who publishes a release | [monikapurpl3](https://github.com/monikapurpl3) |

Changes from anyone else come as pull requests and are reviewed before they are merged.
GitHub makes each release as a draft; it's tried out as a new user would, and published by hand.

## Privacy

This program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it.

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

If a download isn't what this page says, please open an
[issue](https://github.com/monikapurpl3/qpsh/issues).
