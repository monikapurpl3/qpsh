# Shell micro-benchmarks: each segment's wall time in ms.
t() { local now=$EPOCHREALTIME; printf '%-12s %6d ms\n' "$1" $(( (${now/./} - ${T0/./}) / 1000 )); T0=$EPOCHREALTIME; }
cd "$(mktemp -d)"
T0=$EPOCHREALTIME

i=0; while (( i < 300000 )); do (( i++ )); done; t arith

s=aaaa/bbbb/cccc/dddd/eeee/ffff
for (( i = 0; i < 60000; i++ )); do x=${s//a/b}; y=${s#*/}; z=${s%%/*}; w=${#s}; done; t paramexp

f() { local a=$1; return 0; }
for (( i = 0; i < 100000; i++ )); do f $i; done; t function

a=(); for (( i = 0; i < 60000; i++ )); do a+=("$i"); done
for (( i = 0; i < 60000; i++ )); do x=${a[i]}; done; t array

declare -A A; for (( i = 0; i < 30000; i++ )); do A[k$i]=$i; done
for k in "${!A[@]}"; do :; done; for (( i = 0; i < 200; i++ )); do n=${#A[@]}; done; t assoc

for (( i = 0; i < 100000; i++ )); do case "file$i.c" in *.h) ;; *.c|*.cc) ;; esac; done; t case

for (( i = 0; i < 3000; i++ )); do x=$(echo hi); done; t cmdsub

for (( i = 0; i < 60000; i++ )); do echo "line $i of the file"; done > lines.txt; t write
n=0; while read -r l; do (( n++ )); done < lines.txt; t read

for (( i = 0; i < 20000; i++ )); do echo x > /dev/null; echo y >> out.txt; done; t redirect

mkdir d; for (( i = 0; i < 2000; i++ )); do : > d/f$i.c; done
for (( i = 0; i < 100; i++ )); do set -- d/*.c; done; t glob

for (( i = 0; i < 20000; i++ )); do [[ $i == *5* && -n $s ]]; test "$i" -gt 5; done; t test

g() { echo "${FUNCNAME[0]} $1"; }; for (( i = 0; i < 30000; i++ )); do g $i > /dev/null; done; t funcname
