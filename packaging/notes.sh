# The text of a release on GitHub: how to install it, and its part of CHANGELOG.md.
#
#   qpsh packaging/notes.sh VERSION [true if qpsh.exe is signed]
set -eu
cd "$(dirname "$0")/.."
v=${1:?usage: notes.sh VERSION [SIGNED]}
repo=https://github.com/monikapurpl3/qpsh
changes=$(awk -v v="$v" '/^## / { p = $2 == v; next } p' CHANGELOG.md)
if [ -z "$changes" ]; then
  echo "notes.sh: CHANGELOG.md has nothing about $v" >&2
  exit 1
fi
cat << END
Unpack \`qpsh-$v-windows-x64.zip\`, open a terminal in its folder and run

\`\`\`powershell
.\\qpsh.exe --install
\`\`\`

It needs 64-bit Windows and a processor with AVX2 (Intel since 2013, AMD since 2015).
[Installing]($repo/wiki/Installing) has the rest, and how to remove it.

END
if [ "${2-}" = true ]; then
  echo "\`qpsh.exe\` is signed: [code signing policy]($repo/blob/main/docs/code-signing.md)."
else
  echo "\`qpsh.exe\` isn't signed yet, so Windows may warn before it runs it"
  echo "([code signing policy]($repo/blob/main/docs/code-signing.md))."
fi
cat << END
\`SHA256SUMS\` has the archive's checksum, and GitHub's record says which commit
and workflow it was built from:

\`\`\`powershell
gh attestation verify qpsh-$v-windows-x64.zip --repo monikapurpl3/qpsh
\`\`\`

## Changes
$changes
END
