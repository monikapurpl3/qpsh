#!/bin/sh
# The results of build.sh as a wiki page.
#
#   sh tests/projects/table.sh REPOSITORY-URL RUN COMMIT RESULTS...

repo=$1 run=$2 commit=$3
shift 3
cat <<END
Other people's projects, built with qpsh as their own instructions say. No MSYS2,
no patches. Each is downloaded as a release, built, and what came out is run.

END
awk '
    { sub(/\r$/, "") }   # (PowerShell wrote them)
    # name, version, build system (one or two words), compiler, result, time
    $(NF - 2) ~ /^(gcc|clang|cl)$/ {
        if (!($1 in version)) order[++n] = $1
        version[$1] = $2
        made[$1] = NF > 6 ? $3 " " $4 : $3
        r = $(NF - 1)
        cell[$1, $(NF - 2)] = r == "ok" ? "✅ " $NF : r == "skipped" ? "–" : "❌"
    }
    END {
        print "| project | version | build system | gcc | clang | cl |\n|---|---|---|---:|---:|---:|"
        for (i = 1; i <= n; i++) {
            p = order[i]
            print "| " p " | " version[p] " | " made[p] " | " cell[p, "gcc"] " | " cell[p, "clang"] " | " cell[p, "cl"] " |"
        }
    }' "$@"
cat <<END

The time is that of the whole build (configure, make, install, a test) on one of
GitHub's machines with 4 cores. "–": the project itself isn't for that compiler on Windows.
gcc is MinGW's, clang LLVM's for Windows, cl Visual Studio's. What is missing
for a build, such as nasm or cmake, comes from [[organic]].

[This run]($repo/actions/runs/$run) was with $(echo "$commit" | cut -c1-7), on $(date -u +%Y-%m-%d). It is repeated
when qpsh changes, and every Monday. The builds are in
[\`tests/projects/build.sh\`]($repo/blob/main/tests/projects/build.sh); to run them yourself:

\`\`\`sh
qpsh tests/projects/build.sh clang
\`\`\`
END
