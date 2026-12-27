# The wiki's page "Version history", made from CHANGELOG.md.
#
#   sh packaging/history.sh VERSION... > Version-history.md
#
# VERSION...: those that can be downloaded. The first paragraph of a version in
# CHANGELOG.md is its line in the table. What has no version yet is left out.
set -eu
cd "$(dirname "$0")/.."
awk -v released=" $* " -v repo=https://github.com/monikapurpl3/qpsh '
    { sub(/\r$/, "") }
    /^## / {
        skip = $2 !~ /^[0-9]/
        if (skip) next
        n++
        version[n] = $2
        date[n] = $3
        gsub(/[()]/, "", date[n])
        head[n] = substr($0, 4)
        next
    }
    !n || skip { next }                                     # the title and what is before the first one
    { text[n] = text[n] $0 "\n" }
    !done[n] && $0 != "" { short[n] = short[n] (short[n] == "" ? "" : " ") $0 }
    $0 == "" && short[n] != "" { done[n] = 1 }
    END {
        print "All versions of qpsh, the newest first, and what each one brought.\n"
        print "| version | date | in short | |\n|---|---|---|---|"
        for (i = 1; i <= n; i++) {
            anchor = tolower(head[i])
            gsub(/[^a-z0-9 -]/, "", anchor)
            gsub(/ /, "-", anchor)
            get = index(released, " " version[i] " ") ? "[download](" repo "/releases/tag/v" version[i] ")" : "only as source"
            print "| [" version[i] "](#" anchor ") | " date[i] " | " short[i] " | " get " |"
        }
        for (i = 1; i <= n; i++) {
            print "\n## " head[i]
            sub(/\n+$/, "\n", text[i])
            printf "%s", text[i]
        }
        print "\n---\n\nThis page is made from [CHANGELOG.md](" repo "/blob/main/CHANGELOG.md) when a version is released."
    }' CHANGELOG.md
