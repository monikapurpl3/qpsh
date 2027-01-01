# Training workload for profile-guided optimization, run by bench/pgo.sh.
#
#   qpsh bench/train.sh WORKDIR
#
# It does what qpsh does in real use: configure-style scripts, make, text
# tools, archives. The inputs are made here and are not the ones that
# bench/commands.py times. Everything stays in WORKDIR; nothing is fetched.
set -e
W=${1:?usage: train.sh WORKDIR}
mkdir -p "$W"
cd "$W"
rounds=${ROUNDS:-3}

# ------------------------------------------------------------ inputs
awk 'BEGIN {
  srand(7); n = split("alpha beta gamma delta status error warning build object linker symbol value index table color width const static return struct", w, " ")
  for (i = 0; i < 60000; i++) {
    line = sprintf("%06d %s", i, w[int(rand() * n) + 1])
    k = int(rand() * 9) + 2
    for (j = 0; j < k; j++) line = line " " w[int(rand() * n) + 1] (rand() < 0.1 ? "_" int(rand() * 1000) : "")
    print line
  }
}' > words.txt
awk 'BEGIN { srand(3); for (i = 0; i < 40000; i++) printf "%d,name%d,%.3f,%s,2026-%02d-%02d\n", i, rand() * 5000, rand() * 1000, (i % 7 ? "ok" : "failed"), i % 12 + 1, i % 28 + 1 }' > rows.csv
sed 's/ error / fault /; s/^\(0*\)\([0-9]*\) /\2: /' words.txt > words2.txt
mkdir -p src
i=0
while [ $i -lt 150 ]; do
  printf '#include "common.h"\n/* file %d */\nstatic int f%d(int x)\n{\n    return x * %d;\n}\nint g%d(void) { return f%d(@VALUE@); }\n' $i $i $i $i $i > src/file$i.c.in
  i=$((i + 1))
done
echo '#define VERSION "@VERSION@"' > src/common.h.in
# The headers a compiler lists in its dependency files.
mkdir -p "sys include/bits"
i=0
while [ $i -lt 80 ]; do
  : > "sys include/bits/header$i.h"
  printf ' %s/sys\\ include/bits/header%d.h' "$(cygpath -m "$PWD")" $i
  i=$((i + 1))
done > deps.txt

# ------------------------------------------------------------ the shell
shell_work() {
  # The style of autoconf's scripts.
  as_echo='printf %s\n'
  test "${LC_ALL+set}" = set || LC_ALL=C
  for ac_var in cc cxx cpp ld ar ranlib strip nm objdump install mkdir awk sed grep egrep; do
    eval "test \"\${ac_cv_prog_$ac_var+set}\" = set" && continue
    as_save_IFS=$IFS; IFS=:
    for as_dir in $PATH; do
      IFS=$as_save_IFS
      case $as_dir in
        '') as_dir=. ;;
        *[\\/]) ;;
        */usr/*|*/bin/*) as_dir=$as_dir/ ;;
      esac
      test -f "${as_dir}/$ac_var.none" && break
    done
    IFS=$as_save_IFS
    eval "ac_cv_prog_$ac_var=\$ac_var"
    eval "v=\$ac_cv_prog_$ac_var"
    $as_echo "checking for $ac_var... $v" >> config.log
  done
  cat > confdefs.h <<_ACEOF
#define PACKAGE_NAME "training"
#define PACKAGE_VERSION "$1"
_ACEOF
  for h in stdio stdlib string strings inttypes stdint unistd sys_stat sys_types; do
    H=$(echo "HAVE_$h.h" | tr 'a-z.' 'A-Z_')
    cat >> confdefs.h <<_ACEOF
#define $H 1
_ACEOF
    ac_cv=$(sed -n "s/^#define \($H\) .*/\1/p" confdefs.h)
    test "x$ac_cv" = "x$H" || exit 1
  done
  # Functions, locals, arrays, parameter expansion, arithmetic.
  join_by() { local sep=$1 out=$2; shift 2; local a; for a; do out+=$sep$a; done; REPLY=$out; }
  local -a list=()
  local n=0 s
  while ((n < 1500)); do
    s=item$((n * 7 % 113)).tar.gz
    list[n]=${s%%.*}
    [[ ${s##*.} == gz && $s =~ ^item([0-9]+)\. ]] && : "${BASH_REMATCH[1]}"
    s=${s/item/file}; s=${s^^}
    case $s in *1*GZ) ((n % 3)) || : ;; FILE[2-5]*) : ;; *) : ;; esac
    ((++n))
  done
  join_by , "${list[@]:0:200}"
  as_save_IFS=$IFS; IFS=,
  set -- $REPLY
  IFS=$as_save_IFS
  test $# -eq 200
  while read -r a b c rest; do
    [ "$b" = error ] && n=$((n + a % 10)) 2> /dev/null || :
  done < small.txt
  x=$(for i in 1 2 3 4 5 6 7 8; do echo $(($i * $i)); done | paste -sd+)
  (cd src && ls | wc -l) > /dev/null
  { echo one; echo two; } | while read -r l; do echo "<$l>"; done > /dev/null
}

# ------------------------------------------------------------ make
make_work() {
  cat > gen.mk <<'EOF'
SRCS := $(wildcard src/*.c.in)
OBJS := $(patsubst src/%.c.in,obj/%.o,$(SRCS))
NAMES := $(sort $(notdir $(basename $(basename $(SRCS)))))
define rule
$(1)-deps := $$(filter-out src/common.h.in,src/$(1).c.in)
obj/$(1).o: $$($(1)-deps) obj/common.h | obj
	@sed -e 's/@VALUE@/$$(words $$(NAMES))/' $$< > $$@; echo "$$@:$$$$(cat deps.txt)" > $$(@:.o=.d)
endef
all: obj/all.a
obj: ; @mkdir -p $@
obj/common.h: src/common.h.in | obj ; @sed 's/@VERSION@/$(if $(filter 1.%,$(V)),$(V),0)/' $< > $@
$(foreach n,$(NAMES),$(eval $(call rule,$(n))))
obj/all.a: $(OBJS)
	@cat $^ > $@; test -s $@ && echo "linked $(words $^) files" > obj/log
clean: ; @rm -rf obj
-include $(OBJS:.o=.d)
.PHONY: all clean
EOF
  make -s -f gen.mk V=1.$1 -j8
  make -s -f gen.mk V=1.$1 > /dev/null
  make -n -B -f gen.mk > /dev/null
  touch src/file7.c.in
  make -s -f gen.mk
  make -s -f gen.mk clean
  make -s --log=made.log -f gen.mk V=1.$1 -j8
  make -s -f gen.mk clean
}

# ------------------------------------------------------------ text tools
text_work() {
  grep -c error words.txt
  grep -n 'err[ao]r.*warn' words.txt | wc -l
  grep -E '(build|link)er? .*[0-9]{3}$' words.txt | wc -l
  grep -vi 'STATUS' words.txt | wc -l
  grep -F -o -e symbol -e linker words.txt | sort | uniq -c
  grep -rl 'return f1[0-9]*' src | wc -l
  sed -e 's/error/E/g' -e '/warning/d' -e 's/\([a-z]*\) \([a-z]*\)/\2 \1/' words.txt | wc -c
  sed -n '100,200p;/table$/p' words.txt | wc -l
  sed -E ':a;s/^([0-9]+) ([a-z_0-9]+) /\1-\2-/;s/[aeiou]{2}/_/g' small.txt | wc -c
  awk '{ n[$2]++; s += length($0) } END { for (k in n) print n[k], k; print s }' words.txt | sort -rn | head -5
  awk -F, '$4 == "failed" { t += $3; m[substr($5, 1, 7)]++ } END { printf "%.2f %d\n", t, length(m) }' rows.csv
  awk '{ gsub(/[aeiou]/, "#"); $3 = toupper($3); if (/_[0-9]+$/) print }' small.txt | wc -l
  sort words2.txt | tail -1
  sort -S 1M words2.txt | tail -1
  sort -t, -k3,3n rows.csv | head -1
  sort -k2,2 -k1,1nr words.txt | uniq -f1 | wc -l
  cut -d, -f2,4 rows.csv | sort -u | wc -l
  cut -c1-20 words.txt | tr a-z A-Z | tr -s ' ' '\n' | wc
  tr -d '0-9' < words.txt | fold -w 70 | wc -l
  head -c 100000 words.txt | od -An -tx1 | tail -1
  paste -d: rows.csv words.txt | cut -d: -f2 | wc -w
  join -t, <(sort rows.csv | head -2000) <(sort rows.csv | head -1500) | wc -l
  comm -12 <(sort small.txt) <(sort words.txt) | wc -l
  diff small.txt small2.txt | wc -l
  diff -u small.txt small2.txt > small.patch || :
  cp small.txt patched.txt; patch -s patched.txt small.patch; cmp patched.txt small2.txt
  tr ' ' '\t' < words.txt > tabs.txt; expand tabs.txt | unexpand -a | nl | tac | rev | wc -c; expand -t 4 tabs.txt | wc -c
  seq 1 20000 | paste -sd+ | wc -c
  sha256sum words.txt rows.csv; md5sum words.txt; cksum rows.csv; base64 rows.csv | base64 -d | cmp - rows.csv
  printf 'define(`f'"'"', `$1 + $2'"'"')dnl\nf(1, 2) ifelse(eval(3 > 2), 1, `yes'"'"')\n' > t.m4
  i=0; while [ $i -lt 200 ]; do cat t.m4; i=$((i + 1)); done | m4 | wc -l
}

# ------------------------------------------------------------ files, archives
file_work() {
  mkdir -p tree/a/b tree/c
  for d in tree/a tree/a/b tree/c; do cp src/file1?.c.in $d; done
  find tree -name '*.in' -type f | sort | wc -l
  find tree -name 'file1[0-4]*' -exec cat {} + | wc -c
  find . -newer small.txt -print | wc -l
  find tree -type f -print0 | xargs -0 -n 10 wc -l | tail -1
  ls -lR tree | wc -l; ls -1t src | head -3; du -s tree > /dev/null; stat -c '%s %n' src/* | wc -l
  for f in src/file2?.c.in; do b=$(basename "$f" .c.in); d=$(dirname "$f"); test -e "$d/$b.none" || : ; done
  install -m 644 words.txt tree/c/w.txt; cp words.txt tree/c/w2.txt; install -m 644 src/file3.c.in tree/c/i.c; ln -f tree/c/i.c tree/c/j.c; mv tree/c/j.c tree/c/k.c; chmod 644 tree/c/k.c
  tar cf t.tar src tree; tar tf t.tar | wc -l; mkdir -p x; tar xf t.tar -C x; diff -r src x/src
  tar czf t.tgz src tree words.txt; tar xzf t.tgz -C x
  gzip -c words.txt | gzip -dc | cmp - words.txt
  gzip -9c rows.csv | wc -c
  xz -c -2 rows.csv | xz -dc | cmp - rows.csv
  zstd -q -c rows.csv | zstd -dqc | cmp - rows.csv
  bzip2 -c small.txt | bzip2 -dc | cmp - small.txt
  rm -rf tree x
}

# ------------------------------------------------------------ the rest
# What never runs here is optimized for size: every tool and every kind of
# shell operation should run for a moment.
bash_work() {
  local i k line o OPTIND=1 OPTARG
  local -A seen=()
  local -a rows parts
  mapfile -t rows < small.txt
  for line in "${rows[@]:0:1500}"; do
    read -r -a parts <<< "$line"
    k=${parts[1]}
    seen[$k]=$((${seen[$k]:-0} + ${#parts[@]}))
    line=${line//a/A}; line=${line#* }; line=${line% *}; line=${line/%e/E}; line=${line,,}
    printf -v o '%-10s|%04d|%s' "${line:0:8}" "${seen[$k]}" "${line: -3}"
  done
  for k in "${!seen[@]}"; do i="$i $k=${seen[$k]}"; done
  # Long strings, built and taken apart piece by piece.
  o=; for ((i = 0; i < 4000; i++)); do o+=$((i % 10)); done
  for ((i = 0; i < 4000; i++)); do k=${o:i:4}; done
  o=${o//12/-}; o=${o%%-*}; [ ${#o} -eq 1 ]
  for ((i = 0; i < 150; i++)); do
    cd src; cd ..; pushd src > /dev/null; popd > /dev/null
    set -- -a -b "v$i" --; OPTIND=1
    while getopts ab: o; do case $o in a) k=1 ;; b) k=$OPTARG ;; esac; done
    type cd > /dev/null; command -v sed > /dev/null; export X$((i % 9))="$i"; unset X3
    (exit 3) || k=$?
    [ "$k" -eq 3 ] && [ -d src ] && [[ $i == [0-9]* && -f small.txt ]]
    eval "k=\$((i * 2 % 7 << 1 | (i > 5 ? 1 : 0)))"
    : {1..5}{a,b} src/file1[0-9]*.in ~ "${k:=1}" $'\t'
    trap 'k=1' INT; trap - INT
    while read -r k; do :; done < <(printf '%s\n' a b); : & wait $!; k=$((RANDOM % 7))
  done
  shopt -s globstar; for i in 1 2 3; do : **/*.in src/**; done; shopt -u globstar; echo x > >(cat > /dev/null); wait
  printf 'f() { local a=$1; ((a > 0)) && f $((a - 1)); return 0; }\nf 30\nV=(1 2 3)\n' > lib.sh
  for i in 1 2 3 4 5 6 7 8 9 10; do . ./lib.sh; done
  shopt -s extglob; for k in src/*; do case $k in src/@(file|x)+([0-9]).c.in) i=${k##*/} ;; esac; done; shopt -u extglob
  set -e; true; set +e
}

rest_work() {
  local h
  for h in sha1sum sha224sum sha384sum sha512sum b2sum; do $h words.txt rows.csv src/* > sums; $h -c sums; done
  base32 rows.csv | base32 -d | cmp - rows.csv
  # Larger than the pieces that files are read and written in.
  for h in 1 2 3 4 5 6 7 8 9 10 11 12; do cat rows.csv; done > big.csv
  cat big.csv > big2.csv; md5sum < big.csv; sha256sum < big.csv; cksum big.csv; base64 big.csv | base64 -d | cksum
  gzip -c big.csv | gzip -dc | cksum; zstd -qc big.csv | zstd -dqc | cksum; bzip2 -1c big.csv | bzip2 -dc | cksum
  tar cf big.tar big.csv big2.csv; mkdir bigx; tar xf big.tar -C bigx; tar czf big.tgz big.csv; tar xzf big.tgz -C bigx; tar tf big.tgz
  hexdump -C rows.csv | tail -1; xxd small.txt | tail -1; strings t.tar | wc -l
  shuf small.txt | sort -R | wc -l; column -t small.txt | tail -1
  awk '{ print "n" int(NR / 3), "n" NR + 5 }' small.txt | tsort | wc -l
  seq 1000 1300 7000000 | numfmt --to=iec | tail -1; seq 100001 100200 | factor | tail -1
  csplit -s -f part small.txt 1000 2000; split -l 1000 small.txt piece; cat piece* | wc -c
  iconv -f UTF-8 -t UTF-16LE words.txt | iconv -f UTF-16LE -t UTF-8 | wc -c
  unix2dos -q -n small.txt dos.txt; dos2unix -q dos.txt; tee copy.txt < words.txt | wc -l; truncate -s 100 copy.txt
  dd if=words.txt of=copy.txt status=none; dd if=words.txt bs=64k conv=ucase,swab status=none | dd bs=1 count=20000 of=/dev/null status=none
  dd if=small.txt cbs=80 conv=block status=none | dd cbs=80 conv=unblock status=none | wc -l; head -c 100000 < /dev/zero | wc -c
  gzip -c words.txt > w.gz; gunzip -c w.gz | wc -l; zcat w.gz | wc -c; bzip2 -c small.txt | bunzip2 -c | wc -l
  lzma -c small.txt | lzcat | wc -l; xz -c small.txt | xzcat | wc -l; zstd -qc small.txt | zstdcat | wc -l
  for h in 1 2 3 4 5; do
    expr $h + 3; expr abc$h : 'a\(.*\)'; basename /a/b$h.c .c; dirname /a/b/c$h; env A=$h printenv A
    pwd; realpath src/file$h.c.in; readlink -f src; date +%Y-%m-%d; date -d '2026-03-04 05:06:07' +%s; uname -srm; id -u
    tty; nproc; hostname; whoami; which sed; whereis sed; getconf PAGESIZE; cal 3 2026; yes | head -$h; sleep 0; arch; logname
    mktemp -u; mkdir -p rd/$h; rmdir rd/$h; touch ul$h; unlink ul$h; df . ; dir src; cp -r src srccopy$h; du -a srccopy$h | wc -l; ls -R srccopy$h; true; false
  done
  file src/file1.c.in w.gz t.tar; tree src | tail -1; ps > plist; cp -p words.txt w2.txt; mv w2.txt w3.txt; dd if=words.txt of=dd.out bs=4k status=none
  eval set -- "$(getopt -o ab:c:: -l all,file:,color:: -n train -- -ab 'x y' file --col --file="q'r" -cred)"; echo $# "$@"
  less small.txt | wc -l; ls -la --color=always src | wc -c; uptime; groups; timeout 5 true; nice true
}

# ------------------------------------------------------------ libraries
lib_work() {
  mkdir -p pc
  for n in 1 2 3 4 5 6 7 8; do
    printf 'prefix=/opt/x%d\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\n\nName: x%d\nDescription: test\nVersion: 1.%d.0\nRequires: %s\nLibs: -L${libdir} -lx%d\nCflags: -I${includedir} -DX%d\n' $n $n $n "$([ $n -gt 1 ] && echo "x$((n - 1)) >= 1.0")" $n $n > pc/x$n.pc
  done
  PKG_CONFIG_PATH=$PWD/pc pkg-config --cflags --libs x8
  PKG_CONFIG_PATH=$PWD/pc pkg-config --modversion x3
  PKG_CONFIG_PATH=$PWD/pc pkg-config --exists 'x5 > 1.2'
}

head -n 6000 words.txt > small.txt
awk 'BEGIN { print "n=0"; for (i = 0; i < 500; i++) print "n=$((n + 1)); [ $n -gt 0 ] && x=${PATH%%:*}\nif test -n \"$x\"; then\n  : \"$n\"\nfi"; print "echo $n" }' > commands.sh
awk 'NR % 50 { print; next } { print $0, "changed" }' small.txt > small2.txt
r=0
while [ $r -lt $rounds ]; do
  r=$((r + 1))
  shell_work 1.$r
  # A new process for each, as when scripts and makefiles are started.
  "$BASH" -c 'for i in 1 2 3 4 5; do x=$(echo $i | sed s/1/2/); done; [ "$x" = 5 ]'
  # Commands that come in one after another.
  "$BASH" < commands.sh > /dev/null
  cat commands.sh | "$BASH" > /dev/null
  make_work $r
  text_work > /dev/null
  file_work > /dev/null
  lib_work > /dev/null
  bash_work > /dev/null
  rest_work > /dev/null 2>&1 || :
done
echo "training done"
