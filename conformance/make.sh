#!/usr/bin/env qpsh
# GNU make's own test suite, for the make given: conformance/make.sh MAKE FOLDER [TEST...]
#
#   qpsh conformance/make.sh C:/Users/me/.qpsh/bin/make.exe C:/work/make-tests
#   qpsh conformance/make.sh C:/msys64/usr/bin/make.exe C:/work/make-tests-gnu
#
# It gets GNU make's source archive into FOLDER, which must not be there yet, and needs
# MSYS2's perl ($MSYS2, else C:/msys64). bench/guard.py caps what it may use.
set -e
python=$(command -v python) # (not MSYS2's, which comes first below)
make=$(cygpath -u "$1") dir=$2 here=$(cd "$(dirname "$0")/.." && pwd)
msys=${MSYS2:-C:/msys64}
shift 2
mkdir "$dir" && cd "$dir"
curl -fsSL -o make.tar.gz https://ftp.gnu.org/gnu/make/make-4.4.1.tar.gz
echo 'dd16fb1d67bfab79a72f5e8390735c49e3e8e70b4945a15ab1f81ddb78658fb3  make.tar.gz' | sha256sum -c --quiet
tar -xf make.tar.gz
cd make-4.4.1/tests
cp config-flags.pm.W32 config-flags.pm
# A child that can't start make must end. It went on with the rest of the suite, as did the
# children of that one, until there was no memory left.
sed -i 's/^      exec(@_) or die .*/      exec(@_); require POSIX; POSIX::_exit(127);/' test_driver.pl
grep -q '_exit(127)' test_driver.pl
status=0
PATH=$(cygpath -w "$msys/usr/bin") LC_ALL=C "$python" -I "$here/bench/guard.py" --memory 5 --processes 100 "$msys/usr/bin/perl.exe" run_make_tests.pl -make "$make" "$@" </dev/null >"$dir/result.txt" 2>&1 || status=$?
grep '\.\.\.\. ' "$dir/result.txt" | grep -v '\.\.\.\. ok\|N/A' || :
awk 'match($0, /\([0-9]+ passed\)/) { n += substr($0, RSTART + 1) } match($0, /\([0-9]+\/[0-9]+ passed\)/) { n += substr($0, RSTART + 1) } END { print n " checks passed" }' "$dir/result.txt"
exit $status
