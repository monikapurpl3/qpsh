t() { local now=$EPOCHREALTIME; printf '%-12s %6d ms\n' "$1" $(( (${now/./} - ${T0/./}) / 1000 )); T0=$EPOCHREALTIME; }
d=${BENCH_DIR:-.}/bench3.tmp
rm -rf "$d"; mkdir -p "$d/sub/deeper"; cd "$d"
T0=$EPOCHREALTIME
for (( i = 0; i < 20000; i++ )); do echo x > out.txt; done; t redir-file
for (( i = 0; i < 20000; i++ )); do echo x >> out.txt; done; t append-file
for (( i = 0; i < 50000; i++ )); do [ -f out.txt ]; done; t test-file
for (( i = 0; i < 50000; i++ )); do [[ -d sub/deeper ]]; done; t test-dir
for (( i = 0; i < 20000; i++ )); do cd sub/deeper; cd ../..; done; t cd
for (( i = 0; i < 20; i++ )); do for f in /c/Windows/System32/*.dll; do :; done; done; t glob-dll
for (( i = 0; i < 5000; i++ )); do read -r l < out.txt; done; t read-file
cd ..; rm -rf "$d"
