# Security

**Found a weakness?** Please report it privately, with [Report a
vulnerability](https://github.com/monikapurpl3/qpsh/security/advisories/new), and not in
a public issue. The newest release is the one that gets fixes.

What counts: anything that lets a file, an archive, a project, a package index or another
account on the PC do more than the user asked for. For example:

* an archive that `tar` unpacks to another place than the folder, or that makes a tool read
  or write memory it shouldn't;
* text (a file name, an argument, a description from the internet) that is run as a command,
  or that fakes something on the terminal;
* a project that gets its programs run by entering its folder, or by `organic sync` without
  a question;
* `doas` running something else than what the consent prompt shows.

Not a weakness: a script, a makefile or a `./configure` that does harm when you run it. qpsh
gives them your rights, as every shell does.

[What qpsh trusts, checks and stores](https://github.com/monikapurpl3/qpsh/wiki/Security) ·
[How releases are built](docs/code-signing.md)
