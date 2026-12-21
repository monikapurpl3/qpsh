t() { local now=$EPOCHREALTIME; printf '%-12s %6d ms\n' "$1" $(( (${now/./} - ${T0/./}) / 1000 )); T0=$EPOCHREALTIME; }
T0=$EPOCHREALTIME
for (( i = 0; i < 200000; i++ )); do :; done; t forloop
i=0; while (( i < 100000 )); do (( i++ )); done; t while-arith
for (( i = 0; i < 100000; i++ )); do x=$((i * 2 + 1)); done; t arith-exp
for (( i = 0; i < 100000; i++ )); do x=abc; done; t assign
f() { :; }; for (( i = 0; i < 100000; i++ )); do f; done; t call
g() { local a=1; }; for (( i = 0; i < 100000; i++ )); do g; done; t call-local
h() { x=${FUNCNAME[0]}; }; for (( i = 0; i < 50000; i++ )); do h; done; t funcname
for (( i = 0; i < 100000; i++ )); do [[ $i == *5* ]]; done; t dbracket
for (( i = 0; i < 100000; i++ )); do test "$i" -gt 5; done; t testcmd
for (( i = 0; i < 100000; i++ )); do case "f$i.c" in *.h) ;; *.c) ;; esac; done; t case
for (( i = 0; i < 100000; i++ )); do echo x > /dev/null; done; t redir-null
declare -A A; for (( i = 0; i < 20000; i++ )); do A[k$i]=$i; done; t assoc-set
for (( i = 0; i < 300; i++ )); do n=${#A[@]}; done; t assoc-len
for (( i = 0; i < 20; i++ )); do for k in "${!A[@]}"; do :; done; done; t assoc-keys
