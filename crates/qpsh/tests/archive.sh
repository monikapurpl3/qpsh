export LC_ALL=C.UTF-8 TZ=UTC0
sum() { cksum < "$1" | cut -d' ' -f1; }
mkdir -p d/sub d/e; seq 1 200000 > d/big; head -c 9000000 /dev/zero > d/zero; : > d/e/none
for i in 1 2 3 4 5; do echo $i > d/sub/f$i; done
for o in "" -z -j -J --zstd --lzma; do
  tar -c $o -f a.tar d; mkdir x; tar xf a.tar -C x; echo "tar $o $?"
  tar tf a.tar | sort | cksum; cat x/d/big x/d/zero x/d/sub/f3 | cksum; find x -delete
done
for z in gzip bzip2 xz zstd; do
  cat d/big d/zero | $z -c > z; $z -dc z | cksum; cat z z | $z -dc | wc -c
  cp d/big b; $z -q b; echo "$z $? $([ -e b ] && echo kept || echo gone)"
  head -c 9000 z > cut; $z -dc cut > part 2> /dev/null; echo "cut $?"
  find . -maxdepth 1 -name 'b*' -delete
done
echo "append"; tar cf r.tar d/e; tar rf r.tar d/sub/f1; echo $?; tar tf r.tar
echo "cut"; tar cf a.tar d; head -c 1000000 a.tar > cut.tar; mkdir x; tar xf cut.tar -C x 2> /dev/null; echo $?; find x -delete
echo "not a tar"; echo hello > no.tar; tar tf no.tar 2> /dev/null; echo $?; : > no.tar; tar tf no.tar 2> /dev/null; echo $?
echo "two"; cat r.tar a.tar > two.tar; tar tf two.tar | wc -l; tar tif two.tar 2> /dev/null | wc -l
echo "itself"; mkdir self; echo 1 > self/a; (cd self; tar cf it.tar . 2> /dev/null; echo $?; tar tf it.tar)
echo "missing"; tar cf y.tar nothere d/e 2> /dev/null; echo $?; tar tf y.tar; tar xf a.tar nope 2> /dev/null; echo $?
echo "program"; tar -I gzip -cf p.tgz d/e; echo $?; tar -I gzip -tf p.tgz
echo "links"; ln d/sub/f1 hard; tar cf h.tar d/sub/f1 hard; mkdir x; tar xf h.tar -C x; cat x/hard; find x -delete
echo "hashes"; for h in md5sum sha1sum sha224sum sha256sum sha384sum sha512sum b2sum; do cat d/big | $h | cut -c1-32; head -c 1048577 d/zero | $h | cut -c1-32; done
base64 d/big | cksum; base64 d/big | base64 -d | cksum; base64 -w 0 d/big | cksum
