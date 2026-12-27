"""Random files and folders through qpsh's tar and compressors, checked with
Python's own implementations of the formats.

    python -I bench/fuzzfiles.py [KIND...] [--qpsh EXE] [--count 1000] [--seed 1]

The kinds:
  extract   an archive that Python made is unpacked: names, contents, times, links
  create    a folder is packed, and read by Python
  damaged   an archive with changed or missing bytes, or with names that lead out
            of the folder: tar has to end, and write nothing anywhere else
  packed    gzip, bzip2, xz, lzma and zstd, there and back, each with Python
            on the other side
  broken    compressed data with changed or missing bytes: never other data and
            status 0

A case is made from its seed alone, so `--seed N --count 1` repeats one; --keep
leaves its files. Needs Python 3.14 for zstd.
"""
import argparse, bz2, concurrent.futures, compression.zstd as zstd, fnmatch, gzip, io, lzma, os, random, shutil, stat, subprocess, tarfile, tempfile, zlib

EPOCH = 1_000_000_000
STAND_INS = {ord(c): 0xF000 + ord(c) for c in ':?*"<>|'}  # not allowed in Windows' names


def content(r):
    size = r.choice([0, 1, 5, 511, 512, 513, 1000, 10240, r.randrange(70000), r.randrange(70000), r.randrange(400000),
                     r.choice([64, 128, 256, 512, 1024]) * 1024])  # (where a buffer is full just at the end)
    kind = r.random()
    if kind < .25:
        return r.randbytes(size)
    if kind < .5:
        words = [r.randbytes(r.randrange(1, 9)) for _ in range(r.randrange(1, 40))]
        return b''.join(r.choices(words, k=size // 4 + 1))[:size]
    if kind < .7:
        return b''.join(bytes([r.randrange(256)]) * r.choice([1, 3, 4, 5, 255, 256, 259, 260, 1000]) for _ in range(size // 100 + 1))[:size]
    if kind < .8:
        return bytes(size)
    return b''.join(b'line %d of the text\n' % (i % r.choice([3, 1000])) for i in range(size // 18 + 1))[:size]


def tree(r):
    """{name: (kind, content or target, time)}, folders before what is in them."""
    found, folders, taken = {}, [''], set()

    def name(folder):
        while True:
            n = ''.join(r.choices(['a', 'b', 'foo', '.o', '.c', ' ', '-', '_', 'é', 'ж', '日', "'", '$', '%', '(', '#', '1', '&', '=', ',', ':', '?', '*'], k=r.randrange(1, 6)))
            if r.random() < .08:
                n += 'n' * r.choice([80, 97, 98, 99, 100, 101, 150])
            n = n.rstrip(' .') or 'x'
            if not folder and n in ('a:', 'b:'):
                continue  # `a:/x` is on a drive, and tar takes that away
            if len(folder + n) < 600 and (folder + n).lower() not in taken and n.lower() not in ('con', 'nul', 'aux'):
                taken.add((folder + n).lower())
                return folder + n

    for _ in range(r.randrange(1, 14)):
        n, when, kind = name(r.choice(folders)), EPOCH + r.randrange(700_000_000), r.random()
        files = [f for f, v in found.items() if v[0] == 'file']
        if kind < .3:
            found[n] = ('dir', None, when)
            folders.append(n + '/')
        elif kind < .36 and files:
            found[n] = ('link', r.choice(files), when)
        elif kind < .42 and files:
            up = '../' * n.count('/')
            found[n] = ('symlink', up + r.choice(files), when)
        else:
            found[n] = ('file', content(r), when)
    return found


def on_disk(root, n):
    return os.path.join(root, *n.translate(STAND_INS).split('/'))


def write(root, found):
    for n, (kind, v, when) in found.items():
        p = on_disk(root, n)
        if kind == 'dir':
            os.mkdir(p)
        elif kind == 'link':
            os.link(on_disk(root, v), p)
        elif kind == 'symlink':
            os.symlink(v.translate(STAND_INS).replace('/', '\\'), p)
        else:
            with open(p, 'wb') as f:
                f.write(v)
    for n, (kind, v, when) in reversed(found.items()):
        if kind in ('file', 'dir'):
            os.utime(on_disk(root, n), (when, when))


def seen(root):
    """What is on the disk, as {name: (kind, content or target, time)}."""
    found = {}

    def walk(folder, at):
        for e in os.scandir(folder):
            n = at + ''.join(chr(ord(c) - 0xF000) if 0xF000 < ord(c) < 0xF080 else c for c in e.name)
            s = os.lstat(e.path)
            if stat.S_ISLNK(s.st_mode):
                if not os.path.exists(e.path):
                    raise Failed(f'{n}: leads nowhere')
                t = os.readlink(e.path).replace('\\', '/')
                found[n] = ('symlink', ''.join(chr(ord(c) - 0xF000) if 0xF000 < ord(c) < 0xF080 else c for c in t), 0)
            elif stat.S_ISDIR(s.st_mode):
                found[n] = ('dir', None, int(s.st_mtime))
                walk(e.path, n + '/')
            else:
                with open(e.path, 'rb') as f:
                    found[n] = ('file', f.read(), int(s.st_mtime))
    walk(root, '')
    return found


def expected(found):
    """Links are files with the same content and time."""
    out = {}
    for n, (kind, v, when) in found.items():
        if kind == 'link':
            _, v, when = found[v]
            kind = 'file'
        out[n] = (kind, v, 0 if kind == 'symlink' else when)
    return out


def difference(want, got):
    for n in sorted(want.keys() | got.keys()):
        if want.get(n) != got.get(n):
            show = lambda v: v and (v[0], v[1] if v[0] == 'symlink' else v[1] and (len(v[1]), zlib.crc32(v[1])), v[2])
            return f'{n!r}: expected {show(want.get(n))}, got {show(got.get(n))}'


def with_holes(r, t, i, v):
    """A member as from `tar -S`: which parts there are, and only those."""
    parts, at = [], 0
    while at < len(v):
        end = min(len(v), at + r.choice([1, 100, 512, 5000, 60000]))
        if any(v[at:end]) or r.random() < .2:
            parts.append((at, end - at))
        at = end
    parts += [(len(v), 0)] * r.randrange(2)
    data = b''.join(v[p:p + n] for p, n in parts)
    kind = r.choice(['1.0', '0.1', 'old'])
    if t.format == tarfile.GNU_FORMAT or kind == 'old':
        i.type, i.size = b'S', len(data)
        head = bytearray(i.tobuf(tarfile.GNU_FORMAT, 'utf-8'))
        pairs = [b'%011o\0%011o\0' % p for p in parts]
        h = head[-512:]
        h[386:482] = b''.join(pairs[:4]).ljust(96, b'\0')
        h[482], h[483:495] = len(pairs) > 4, b'%011o\0' % len(v)
        h[148:156] = b' ' * 8
        h[148:156] = b'%06o\0 ' % sum(h)
        head[-512:] = h
        for k in range(4, len(pairs), 21):
            head += b''.join(pairs[k:k + 21]).ljust(504, b'\0') + bytes([len(pairs) > k + 21]) + bytes(7)
        t.fileobj.write(head + data + bytes(-len(data) % 512))
        t.offset += len(head) + len(data) + -len(data) % 512
        return
    i.pax_headers = {'GNU.sparse.name': i.name, 'GNU.sparse.realsize' if kind == '1.0' else 'GNU.sparse.size': str(len(v))}
    if kind == '1.0':
        i.pax_headers |= {'GNU.sparse.major': '1', 'GNU.sparse.minor': '0'}
        text = ''.join(f'{n}\n' for n in [len(parts), *sum(parts, ())]).encode()
        data = text + bytes(-len(text) % 512) + data
    else:
        i.pax_headers['GNU.sparse.map'] = ','.join(map(str, sum(parts, ())))
    i.name, i.size = 'GNUSparseFile.1/x', len(data)
    t.addfile(i, io.BytesIO(data))


def archive(r, found, fmt=None):
    fmt = fmt or r.choice([tarfile.USTAR_FORMAT, tarfile.GNU_FORMAT, tarfile.PAX_FORMAT])
    packing = r.choice(['', '', 'gz', 'bz2', 'xz', 'zst'])
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode='w:' + packing, format=fmt, encoding='utf-8') as t:
        for n, (kind, v, when) in found.items():
            i = tarfile.TarInfo(r.choice(['', '', './']) + n)
            i.mtime, i.uname, i.gname = when, r.choice(['', 'user', 'ж']), 'group'
            i.uid = r.choice([0, 1000, 2097151])
            if kind == 'dir':
                i.type, i.mode = tarfile.DIRTYPE, 0o755
            elif kind == 'link':
                i.type, i.linkname = tarfile.LNKTYPE, v
            elif kind == 'symlink':
                i.type, i.linkname = tarfile.SYMTYPE, v
            else:
                i.size = len(v)
            if kind == 'file' and fmt != tarfile.USTAR_FORMAT and r.random() < .2:
                with_holes(r, t, i, v)
                continue
            try:
                t.addfile(i, io.BytesIO(v) if kind == 'file' else None)
            except ValueError:  # too long a name for ustar
                return archive(r, found, tarfile.PAX_FORMAT)
    return out.getvalue(), packing


class Failed(Exception):
    pass


def run(cwd, *cmd, data=None, limit=30):
    try:
        p = subprocess.run([a.qpsh, '-c', '"$@"', 'sh', *cmd], cwd=cwd, input=data if data is not None else b'', capture_output=True, timeout=limit)
    except subprocess.TimeoutExpired:
        raise Failed(f'{cmd}: still running after {limit} s')
    # (A build with AddressSanitizer, bench/asan.sh, on a Windows newer than that.)
    p.stderr = b''.join(l for l in p.stderr.splitlines(True) if not l.startswith(b'interception_win: '))
    if b'AddressSanitizer' in p.stderr:
        raise Failed(f'{cmd}: {p.stderr[:1500].decode(errors="replace")}')
    if p.returncode > 255 or p.returncode in (101, 134, 139) or b'panicked' in p.stderr:
        raise Failed(f'{cmd}: crashed, status {p.returncode}: {p.stderr[-300:]}')
    return p


def well(p, cmd):
    if p.returncode or p.stderr:
        raise Failed(f'{cmd}: status {p.returncode}, {p.stderr[-400:]}')
    return p


def extract(r, d):
    found = tree(r)
    data, packing = archive(r, found)
    os.mkdir(f'{d}/out')
    stdin = r.random() < .3
    if not stdin:
        with open(f'{d}/a.tar', 'wb') as f:
            f.write(data)
    cmd = ['tar', r.choice(['-xf', '-xpf']), '-' if stdin else 'a.tar', '-C', 'out']
    if stdin and packing:
        cmd.insert(1, {'gz': '-z', 'bz2': '-j', 'xz': '-J', 'zst': '--zstd'}[packing])
    well(run(d, *cmd, data=data if stdin else None), cmd)
    if bad := difference(expected(found), seen(f'{d}/out')):
        raise Failed(f'{cmd}: {bad}')
    if not stdin:
        names = well(run(d, 'tar', 'tf', 'a.tar', '--quoting-style=literal'), 'tar tf').stdout.decode().splitlines()
        if {n.removeprefix('./').rstrip('/') for n in names} != set(found):
            raise Failed(f'tar tf: {names}')


def create(r, d):
    found = tree(r)
    os.mkdir(f'{d}/in')
    write(f'{d}/in', found)
    fmt = r.choice(['gnu', 'gnu', 'pax', 'posix', 'ustar'])
    pack, mode = r.choice([([], ''), ([], ''), (['-z'], 'gz'), (['-j'], 'bz2'), (['-J'], 'xz'), (['--zstd'], 'zst'), (['-I', 'gzip -9'], 'gz')])
    if fmt == 'ustar' and any(len(n.encode()) > 99 or v[0] == 'symlink' and len(v[1].encode()) > 99 for n, v in found.items()):
        fmt = 'pax'
    cmd = ['tar', '-c', *pack, f'--format={fmt}', *r.choice([[], ['--sort=name']])]
    want = expected(found)
    if r.random() < .2:
        cmd.append('--mtime=@1234567890')
        want = {n: (k, v, 0 if k == 'symlink' else 1234567890) for n, (k, v, _) in want.items()}
    if r.random() < .3:
        pattern = r.choice(['*.o', 'a*', '*b', '[ab]', 'foo?', 'x', './a', '*é*'])
        cmd.append('--exclude=' + pattern)
        # A match with the whole name or from any slash on; `*` takes slashes too.
        ends = lambda n: [n] + [n[i + 1:] for i, c in enumerate(n) if c == '/']
        gone = {n for n in want if any(fnmatch.fnmatchcase(e, pattern) for e in ends('./' + n))}
        want = {n: v for n, v in want.items() if not any(n == g or n.startswith(g + '/') for g in gone)}
    out = r.random() < .3
    cmd += ['-f', '-' if out else '../a.tar', '.']
    p = well(run(f'{d}/in', *cmd), cmd)
    data = p.stdout if out else open(f'{d}/a.tar', 'rb').read()
    got, seen_files = {}, {}
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:' + mode, encoding='utf-8') as t:
        for i in t:
            n = i.name.removeprefix('./')
            if n in ('.', ''):
                continue
            if i.isdir():
                got[n] = ('dir', None, int(i.mtime))
            elif i.issym():
                got[n] = ('symlink', i.linkname, 0)
            elif i.islnk():
                got[n] = got[i.linkname.removeprefix('./')]
            else:
                got[n] = ('file', t.extractfile(i).read(), int(i.mtime))
    if bad := difference(want, got):
        raise Failed(f'{cmd}: {bad}')


def damage(r, data):
    data = bytearray(data)
    for _ in range(r.choice([1, 1, 2, 5])):
        kind = r.random()
        at = r.randrange(len(data)) if data else 0
        if kind < .3:
            del data[at:]
        elif kind < .7 and data:
            data[at] ^= 1 << r.randrange(8)
        elif kind < .8 and data:
            data[at:at + r.randrange(1, 40)] = r.randbytes(r.randrange(40))
        elif kind < .9:
            data[at:at] = data[r.randrange(len(data) + 1):][:r.randrange(600)]
        elif data:  # one field of a tar header
            block = at // 512 * 512
            field, size = r.choice([(0, 100), (124, 12), (136, 12), (148, 8), (156, 1), (157, 100), (345, 155)])
            data[block + field:block + field + size] = r.randbytes(size) if r.random() < .5 else r.choice([b'\xff', b'7', b'\0', b'\x80']) * size
    return bytes(data)


def checksums(data):
    """With right checksums, so that what is in the headers counts."""
    data = bytearray(data)
    for at in range(0, len(data) - 511, 512):
        h = data[at:at + 512]
        if h[257:262] == b'ustar':
            h[148:156] = b' ' * 8
            data[at + 148:at + 156] = b'%06o\0 ' % sum(h)
    return bytes(data)


def damaged(r, d):
    found = tree(r)
    os.makedirs(f'{d}/box/out')
    if r.random() < .4:
        evil = []
        for _ in range(r.randrange(1, 4)):
            evil.append((r.choice(['../evil', 'a/../../evil', '/evil-qpsh-fuzz', '..\\evil', 'link/evil', 'link2/evil', 'a\\..\\..\\evil', 'c:evil', './../evil', '..', 'link', '.']), 'file', b'evil'))
        for _ in range(r.randrange(3)):
            evil.insert(r.randrange(len(evil)), (r.choice(['link', 'link2', 'link/link2']), r.choice(['symlink', 'link']), r.choice(['..', '../', '../..', d + '/box', 'link', '../evil', '.'])))
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode='w:') as t:
            for n, kind, v in evil:
                i = tarfile.TarInfo(n)
                if kind == 'file':
                    i.size = len(v)
                else:
                    i.type, i.linkname = tarfile.SYMTYPE if kind == 'symlink' else tarfile.LNKTYPE, v
                t.addfile(i, io.BytesIO(v) if kind == 'file' else None)
        data = out.getvalue()
    else:
        data, packing = archive(r, found)
        data = damage(r, data)
        if not packing and r.random() < .7:
            data = checksums(data)
    with open(f'{d}/box/a.tar', 'wb') as f:
        f.write(data)
    run(f'{d}/box', 'tar', 'xf', 'a.tar', '-C', 'out')
    run(f'{d}/box', 'tar', 'tvf', 'a.tar')
    left = sorted(os.listdir(f'{d}/box')) + sorted(os.listdir(d))
    if left != ['a.tar', 'out', 'box'] or open(f'{d}/box/a.tar', 'rb').read() != data:
        raise Failed(f'written outside: {left}')
    for root in ('C:/evil-qpsh-fuzz', os.path.splitdrive(a.qpsh)[0] + '/evil-qpsh-fuzz'):
        if os.path.exists(root):
            raise Failed(f'{root} was written')


def pack(r, tool, data):
    """Compressed by Python in one of the ways the format allows."""
    parts = [data]
    if r.random() < .25:
        at = r.randrange(len(data) + 1)
        parts = [data[:at], data[at:]]
    out = b''
    for part in parts:
        if tool == 'gzip':
            c = zlib.compressobj(r.randrange(10), wbits=31, memLevel=r.randrange(1, 10), strategy=r.choice([0, 0, 1, 2, 3, 4]))
            at = r.randrange(len(part) + 1)
            out += c.compress(part[:at]) + c.flush(r.choice([zlib.Z_NO_FLUSH, zlib.Z_SYNC_FLUSH, zlib.Z_FULL_FLUSH])) + c.compress(part[at:]) + c.flush()
        elif tool == 'bzip2':
            out += bz2.compress(part, r.randrange(1, 10))
        elif tool == 'xz':
            chain = [{'id': lzma.FILTER_LZMA2, 'preset': r.choice([0, 1, 6, 6 | lzma.PRESET_EXTREME]), 'lc': r.randrange(5), 'lp': 0, 'pb': r.randrange(5)}]
            if r.random() < .3:
                chain.insert(0, r.choice([{'id': lzma.FILTER_DELTA, 'dist': r.randrange(1, 257)}, {'id': lzma.FILTER_X86}, {'id': lzma.FILTER_ARM}]))
            out += lzma.compress(part, check=r.choice([lzma.CHECK_CRC32, lzma.CHECK_CRC64, lzma.CHECK_SHA256]), filters=chain)
        elif tool == 'lzma':
            return lzma.compress(data, lzma.FORMAT_ALONE, preset=r.choice([0, 6]))
        else:
            o = {zstd.CompressionParameter.compression_level: r.choice([-5, 1, 3, 9, 19]), zstd.CompressionParameter.checksum_flag: 1}
            if r.random() < .3:
                o[zstd.CompressionParameter.enable_long_distance_matching] = 1
            c = zstd.ZstdCompressor(options=o)
            out += c.compress(part) + c.flush()
    return out


UNPACK = {'gzip': gzip.decompress, 'bzip2': bz2.decompress, 'xz': lzma.decompress, 'lzma': lzma.decompress, 'zstd': zstd.decompress}


def packed(r, d):
    data, tool = content(r), r.choice(list(UNPACK))
    if r.random() < .05:
        data = data * (3_000_000 // (len(data) + 1))
    level = r.choice([None, '-1', '-6', '-9', '-3'])
    cmd = [tool, '-c'] + ([level] if level else []) + (r.choice([[], ['-T0'], ['-T3']]) if tool in ('xz', 'zstd') else [])
    p = well(run(d, *cmd, data=data), cmd)
    if UNPACK[tool](p.stdout) != data:
        raise Failed(f'{cmd}: Python reads other data')
    cmd = [tool, '-dc'] + (r.choice([[], ['-T0'], ['-T3']]) if tool == 'xz' else [])
    if well(run(d, *cmd, data=pack(r, tool, data)), cmd).stdout != data:
        raise Failed(f'{cmd}: other data')
    # Files, in place.
    suffix = {'gzip': '.gz', 'bzip2': '.bz2', 'xz': '.xz', 'lzma': '.lzma', 'zstd': '.zst'}[tool]
    name = r.choice(['f', 'a b', 'ж'])
    with open(f'{d}/{name}', 'wb') as f:
        f.write(data)
    os.utime(f'{d}/{name}', (EPOCH, EPOCH))
    well(run(d, tool, '-q', name), [tool, name])
    if os.listdir(d) != ([name + suffix] if tool != 'zstd' else sorted([name, name + suffix])):
        raise Failed(f'{tool} {name}: left {os.listdir(d)}')
    if tool == 'zstd':
        os.remove(f'{d}/{name}')
    well(run(d, tool, '-dq', name + suffix), [tool, '-d', name + suffix])
    if open(f'{d}/{name}', 'rb').read() != data or int(os.stat(f'{d}/{name}').st_mtime) != EPOCH:
        raise Failed(f'{tool} -d {name}{suffix}: other data or time')


def broken(r, d):
    data, tool = content(r), r.choice(['gzip', 'bzip2', 'xz', 'zstd'])
    whole = pack(r, tool, data)
    bad = damage(r, whole)
    if bad == whole:
        return
    p = run(d, tool, '-dc', data=bad)
    if p.returncode == 0 and p.stdout != data:
        try:
            if UNPACK[tool](bad) == p.stdout:
                return  # still a good file, of something else (a member less)
        except Exception as e:
            raise Failed(f'{tool} -dc: status 0 with {len(p.stdout)} bytes instead of {len(data)}; Python says {e!r}')
        raise Failed(f'{tool} -dc: status 0 with other data')
    if p.returncode and not p.stderr:
        raise Failed(f'{tool} -dc: status {p.returncode} without a word')


KINDS = {f.__name__: f for f in (extract, create, damaged, packed, broken)}

a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument('kinds', nargs='*', metavar='KIND', help='all of them if none is given')
a.add_argument('--qpsh', default='target/release/qpsh.exe')
a.add_argument('--count', type=int, default=1000, help='of each kind')
a.add_argument('--seed', type=int, default=1)
a.add_argument('--keep', action='store_true')
a.add_argument('--jobs', type=int, default=(os.cpu_count() or 8) // 2)
a = a.parse_args()
a.qpsh = os.path.abspath(a.qpsh)
if unknown := set(a.kinds) - KINDS.keys():
    raise SystemExit(f'no such kind: {", ".join(unknown)}')


def case(kind, seed, top):
    d = os.path.join(top, f'{kind}{seed}')
    os.mkdir(d)
    try:
        KINDS[kind](random.Random(f'{kind} {seed}'), d.replace('\\', '/') if len(d) < 60 else d)
        return None
    except Failed as e:
        return str(e)
    finally:
        if not a.keep:
            shutil.rmtree(d, ignore_errors=True)


top = tempfile.mkdtemp(prefix='fuzzfiles')
failed = 0
try:
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
        for kind in a.kinds or KINDS:
            seeds = range(a.seed, a.seed + a.count)
            results = list(pool.map(lambda s: case(kind, s, top), seeds))
            bad = [(s, e) for s, e in zip(seeds, results) if e]
            for s, e in bad[:10]:
                print(f'{kind}, seed {s}: {e}')
            print(f'{kind}: {len(seeds)} cases, {len(bad)} wrong', flush=True)
            failed += len(bad)
finally:
    if a.keep:
        print(top)
    else:
        shutil.rmtree(top, ignore_errors=True)
raise SystemExit(failed > 0)
