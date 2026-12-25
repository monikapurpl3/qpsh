//! Differential tests against the reference tools in MSYS2 (skipped when
//! they are not installed).

use qcore::stream::{in_memory, Error};
use std::path::{Path, PathBuf};
use std::process::Command;

const MSYS: &str = "C:/msys64/usr/bin";

fn tool(name: &str) -> Option<PathBuf> {
    let p = Path::new(MSYS).join(format!("{name}.exe"));
    p.exists().then_some(p)
}

/// Some test data: text, binary-ish, repetitive, random-ish.
pub fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let mut text = Vec::new();
    for i in 0..20000 {
        text.extend_from_slice(format!("line {i}: the quick brown fox jumps over the lazy dog {}\n", i * 7919 % 1000).as_bytes());
    }
    let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let mut rnd = Vec::with_capacity(300_000);
    let mut x: u32 = 0x1234_5678;
    for _ in 0..300_000 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        rnd.push((x >> 24) as u8);
    }
    vec![("empty", Vec::new()), ("one", b"a".to_vec()), ("text", text), ("exe", exe[..exe.len().min(3_000_000)].to_vec()), ("zeros", vec![0u8; 1_000_000]), ("random", rnd)]
}

fn compress_with(t: &Path, args: &[&str], data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut c = Command::new(t).args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut stdin = c.stdin.take().unwrap();
    let d = data.to_vec();
    let w = std::thread::spawn(move || stdin.write_all(&d));
    let o = c.wait_with_output().unwrap();
    w.join().unwrap().unwrap();
    assert!(o.status.success(), "{t:?} {args:?} failed");
    o.stdout
}

#[test]
fn xz_decode_matches_reference() {
    let Some(xz) = tool("xz") else { return };
    let opts: &[&[&str]] = &[
        &["-0"],
        &["-1"],
        &["-6"],
        &["-9e"],
        &["--check=crc32"],
        &["--check=sha256"],
        &["--check=none"],
        &["--x86", "--lzma2"],
        &["--arm64", "--lzma2"],
        &["--arm", "--lzma2"],
        &["--armthumb", "--lzma2"],
        &["--powerpc", "--lzma2"],
        &["--sparc", "--lzma2"],
        &["--delta=dist=4", "--lzma2"],
        &["-T4", "--block-size=100000"],
        &["--lzma2=lc=0,lp=2,pb=0"],
        &["--format=lzma"],
    ];
    for (name, data) in samples() {
        for o in opts {
            let mut args = vec!["-c"];
            args.extend_from_slice(o);
            let comp = compress_with(&xz, &args, &data);
            let got = if o.contains(&"--format=lzma") {
                decode_alone(&comp).unwrap_or_else(|e| panic!("{name} {o:?}: {e}"))
            } else {
                crate::xz::decode(&comp, true).unwrap_or_else(|e| panic!("{name} {o:?}: {e}"))
            };
            assert!(got == data, "{name} {o:?}: output differs");
        }
    }
    // Concatenated streams with padding.
    let a = compress_with(&xz, &["-c"], b"first\n");
    let b = compress_with(&xz, &["-c", "--check=sha256"], b"second\n");
    let mut cat = a.clone();
    cat.extend_from_slice(&[0, 0, 0, 0]);
    cat.extend_from_slice(&b);
    assert_eq!(crate::xz::decode(&cat, true).unwrap(), b"first\nsecond\n");
    assert_eq!(crate::xz::list_info(&cat).unwrap().len(), 2);
    // Corruption is detected.
    let mut bad = a.clone();
    let n = bad.len();
    bad[n / 2] ^= 0x55;
    assert!(crate::xz::decode(&bad, true).is_err());
}

fn decode_alone(b: &[u8]) -> Result<Vec<u8>, String> {
    let (out, r) = in_memory(b, |r, w| crate::xz::decode_stream(r, w, crate::xz::What::Alone, true));
    r.map(|_| out)
}

/// The same result however few bytes at a time there are; of a stream that
/// is cut off, what was there, and an error.
#[test]
fn in_pieces() {
    use std::io::{BufRead, Write};
    type Filter = Box<dyn Fn(&mut dyn BufRead, &mut dyn Write) -> Result<(u64, u64), Error> + Sync>;
    let mt = xz_opts(1, crate::xz::CHECK_CRC64, 4);
    let mt = crate::xz::EncodeOptions { block_size: Some(200_000), ..mt };
    let all: Vec<(&str, Filter, Filter)> = vec![
        ("bzip2", Box::new(|r, w| crate::bzip2::compress_stream(r, w, 1, 4)), Box::new(|r, w| crate::bzip2::decompress_stream(r, w).map(|d| (d.0, d.1)))),
        ("xz", Box::new(move |r, w| crate::xz::encode_stream(r, w, &mt)), Box::new(|r, w| crate::xz::decode_stream(r, w, crate::xz::What::All, true))),
        ("zstd", Box::new(|r, w| crate::zstd::compress_stream(r, w, 3, 4, None)), Box::new(crate::zstd::decompress_stream)),
    ];
    let mut data = samples();
    // Runs that end where blocks and buffers do.
    data.push(("runs", (0..700_000u32).map(|i| (i / 255 % 3 + (i / 4099) % 2) as u8).collect()));
    std::thread::scope(|s| {
        for (tool, pack, unpack) in &all {
            for (name, data) in &data {
                s.spawn(move || {
                    let (whole, r) = in_memory(data, pack);
                    assert_eq!(r.unwrap(), (data.len() as u64, whole.len() as u64), "{tool} {name}");
                    for step in [1009, 65_536] {
                        let mut out = Vec::new();
                        pack(&mut std::io::BufReader::with_capacity(step, &data[..]), &mut out).unwrap();
                        assert!(out == whole || *tool == "zstd", "{tool} {name} {step}");
                        let mut back = Vec::new();
                        let n = unpack(&mut std::io::BufReader::with_capacity(step, &out[..]), &mut back).unwrap();
                        assert!(back == *data && n == (out.len() as u64, data.len() as u64), "{tool} {name} {step}");
                    }
                    for cut in [whole.len() * 2 / 3, whole.len() - 1] {
                        let (out, r) = in_memory(&whole[..cut], unpack);
                        assert!(r.is_err() && data.starts_with(&out), "{tool} {name} {cut}");
                        assert!(cut < whole.len() - 1 || data.len() < 900_000 || out.len() > data.len() / 2, "{tool} {name}: {} of {}", out.len(), data.len());
                    }
                });
            }
        }
    });
}

fn xz_opts(level: u32, check: u8, threads: usize) -> crate::xz::EncodeOptions {
    crate::xz::EncodeOptions { lzma: crate::xz::LzmaOptions::preset(level, false), check, threads, block_size: None, filters: Vec::new() }
}

#[test]
fn xz_encode_roundtrip_and_reference() {
    let xz = tool("xz");
    for (name, data) in samples() {
        for (level, check, threads) in [(0, 4, 1), (1, 1, 1), (6, 4, 1), (6, 10, 4), (9, 0, 1)] {
            let o = xz_opts(level, check, threads);
            let c = crate::xz::encode(&data, &o).unwrap();
            let d = crate::xz::decode(&c, true).unwrap_or_else(|e| panic!("{name} -{level}: {e}"));
            assert!(d == data, "{name} -{level}: roundtrip differs");
            if let Some(xz) = &xz {
                // The reference decoder must accept it.
                let back = compress_with(xz, &["-dc"], &c);
                assert!(back == data, "{name} -{level}: xz -d output differs");
            }
        }
        let mut o = xz_opts(6, 4, 1);
        o.filters = vec![(crate::xz::FILTER_X86, Vec::new())];
        let c = crate::xz::encode(&data, &o).unwrap();
        assert!(crate::xz::decode(&c, true).unwrap() == data, "{name} x86");
        let a = in_memory(&data, |r, w| crate::xz::encode_alone_stream(r, w, &crate::xz::LzmaOptions::preset(6, false))).0;
        assert!(decode_alone(&a).unwrap() == data, "{name} lzma alone");
        if let Some(xz) = &xz {
            assert!(compress_with(xz, &["-dc", "--format=lzma"], &a) == data, "{name}: xz -d --format=lzma differs");
        }
    }
}

/// Ratio/speed against the reference: QARCHIVE_BENCH=file cargo test
/// --release -p qarchive bench -- --ignored --nocapture
#[test]
#[ignore]
fn bench_xz() {
    let Ok(path) = std::env::var("QARCHIVE_BENCH") else { return };
    let data = std::fs::read(&path).unwrap();
    let xz = if std::env::var("QARCHIVE_BENCH_NOREF").is_ok() { None } else { tool("xz") };
    let levels: Vec<u32> = match std::env::var("QARCHIVE_BENCH_LEVEL") {
        Ok(l) => vec![l.parse().unwrap()],
        Err(_) => vec![0, 1, 3, 6, 9],
    };
    for level in levels {
        let o = xz_opts(level, 4, 1);
        let t = std::time::Instant::now();
        let c = crate::xz::encode(&data, &o).unwrap();
        let ours = t.elapsed().as_secs_f64();
        let t = std::time::Instant::now();
        let d = crate::xz::decode(&c, true).unwrap();
        let dt = t.elapsed().as_secs_f64();
        assert!(d == data);
        let mut line = format!("-{level}: ours {:>10} B {:6.2}s (decode {:5.3}s)", c.len(), ours, dt);
        if let Some(xz) = &xz {
            let t = std::time::Instant::now();
            let r = compress_with(xz, &["-c", "-T1", &format!("-{level}")], &data);
            let theirs = t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let _ = compress_with(xz, &["-dc"], &r);
            let rdt = t.elapsed().as_secs_f64();
            line.push_str(&format!(" | xz {:>10} B {:6.2}s (decode {:5.3}s) | size {:+.1}%", r.len(), theirs, rdt, (c.len() as f64 / r.len() as f64 - 1.0) * 100.0));
        }
        println!("{line}");
    }
}

/// Decode speed: QARCHIVE_DECODE=file.xz cargo test --release -p qarchive bench_decode -- --ignored --nocapture
#[test]
#[ignore]
fn bench_decode() {
    let Ok(path) = std::env::var("QARCHIVE_DECODE") else { return };
    let data = std::fs::read(&path).unwrap();
    let mut best = f64::MAX;
    let mut n = 0;
    for _ in 0..15 {
        let t = std::time::Instant::now();
        let d = crate::xz::decode(&data, true).unwrap();
        best = best.min(t.elapsed().as_secs_f64());
        n = d.len();
    }
    println!("decode: {} MB, best {best:.3}s = {:.0} MB/s", n >> 20, n as f64 / best / 1e6);
}


#[test]
fn bzip2_roundtrip_and_reference() {
    let bz = tool("bzip2");
    for (name, data) in samples() {
        for level in [1u32, 9] {
            let c = crate::bzip2::compress(&data, level).unwrap();
            let d = crate::bzip2::decompress(&c).unwrap_or_else(|e| panic!("{name} -{level}: {e}"));
            assert!(d == data, "{name} -{level}: roundtrip differs");
            if let Some(bz) = &bz {
                assert!(compress_with(bz, &["-dc"], &c) == data, "{name} -{level}: bzip2 -d differs");
                let r = compress_with(bz, &["-c", &format!("-{level}")], &data);
                assert!(crate::bzip2::decompress(&r).unwrap() == data, "{name}: reference stream");
            }
        }
    }
    let mut bad = crate::bzip2::compress(b"hello hello hello world", 9).unwrap();
    let n = bad.len();
    bad[n / 2] ^= 1;
    assert!(crate::bzip2::decompress(&bad).is_err());
}

#[test]
fn zstd_roundtrip_and_reference() {
    let zs = tool("zstd");
    for (name, data) in samples() {
        for level in [1i32, 3, 19] {
            let c = crate::zstd::compress(&data, level).unwrap();
            let d = crate::zstd::decompress(&c).unwrap_or_else(|e| panic!("{name} -{level}: {e}"));
            assert!(d == data, "{name} -{level}: roundtrip differs");
            if let Some(zs) = &zs {
                assert!(compress_with(zs, &["-dcq"], &c) == data, "{name} -{level}: zstd -d differs");
            }
        }
        if let Some(zs) = &zs {
            for level in ["-1", "-3", "-19"] {
                let r = compress_with(zs, &["-cq", level], &data);
                assert!(crate::zstd::decompress(&r).unwrap() == data, "{name} {level}: reference stream");
            }
        }
    }
}

/// QARCHIVE_BENCH=file cargo test --release -p qarchive bench_bz_zst -- --ignored --nocapture
#[test]
#[ignore]
fn bench_bz_zst() {
    let Ok(path) = std::env::var("QARCHIVE_BENCH") else { return };
    let data = std::fs::read(&path).unwrap();
    let time = |f: &dyn Fn() -> Vec<u8>| {
        let t = std::time::Instant::now();
        let r = f();
        (r, t.elapsed().as_secs_f64())
    };
    let (c, t) = time(&|| crate::bzip2::compress(&data, 9).unwrap());
    let (_, dt) = time(&|| crate::bzip2::decompress(&c).unwrap());
    let mut line = format!("bzip2 -9: ours {:>10} B {:6.2}s (decode {:5.2}s)", c.len(), t, dt);
    if let Some(bz) = tool("bzip2") {
        let (r, rt) = time(&|| compress_with(&bz, &["-c", "-9"], &data));
        let (_, rdt) = time(&|| compress_with(&bz, &["-dc"], &r));
        line.push_str(&format!(" | ref {:>10} B {:6.2}s (decode {:5.2}s) | size {:+.1}%", r.len(), rt, rdt, (c.len() as f64 / r.len() as f64 - 1.0) * 100.0));
    }
    println!("{line}");
    for level in [3, 9] {
        let (c, t) = time(&|| crate::zstd::compress(&data, level).unwrap());
        let (_, dt) = time(&|| crate::zstd::decompress(&c).unwrap());
        let mut line = format!("zstd -{level}: ours {:>10} B {:6.2}s (decode {:5.2}s)", c.len(), t, dt);
        if let Some(zs) = tool("zstd") {
            let lv = format!("-{level}");
            let (r, rt) = time(&|| compress_with(&zs, &["-cq", &lv], &data));
            let (_, rdt) = time(&|| compress_with(&zs, &["-dcq"], &r));
            line.push_str(&format!(" | ref {:>10} B {:6.2}s (decode {:5.2}s) | size {:+.1}%", r.len(), rt, rdt, (c.len() as f64 / r.len() as f64 - 1.0) * 100.0));
        }
        println!("{line}");
    }
}

#[test]
fn zstd_parallel_jobs() {
    let mut data = Vec::new();
    let mut x: u32 = 7;
    while data.len() < 20 << 20 {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        data.extend_from_slice(format!("record {} value {} tag{}\n", x % 100_000, x >> 20, x % 7).as_bytes());
    }
    for level in [1, 6] {
        let c = crate::zstd::compress(&data, level).unwrap();
        assert!(crate::zstd::decompress(&c).unwrap() == data, "level {level}");
        if let Some(zs) = tool("zstd") {
            assert!(compress_with(&zs, &["-dcq"], &c) == data, "level {level}: zstd -d");
        }
    }
}


/// A header of 512 bytes as GNU tar writes it, with `more` put in it.
fn header(name: &str, flag: u8, size: usize, more: &[(usize, &[u8])]) -> Vec<u8> {
    let mut h = vec![0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..107].copy_from_slice(b"0000644");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[156] = flag;
    h[257..265].copy_from_slice(b"ustar  \0");
    for (at, b) in more {
        h[*at..at + b.len()].copy_from_slice(b);
    }
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

fn padded(b: &[u8]) -> Vec<u8> {
    let mut v = b.to_vec();
    v.resize(b.len().next_multiple_of(512), 0);
    v
}

/// The members of an archive: name, kind, contents.
fn members(mut a: &[u8]) -> Vec<(String, crate::tar::Kind, Vec<u8>)> {
    let mut r = crate::tar::Reader::new(&mut a);
    let mut out = Vec::new();
    while let Some(e) = r.next().unwrap() {
        let mut v = Vec::new();
        r.all(&mut v).unwrap();
        assert_eq!(v.len() as u64, e.size);
        out.push((e.path, e.kind, v));
    }
    out
}

/// What GNU tar -S writes: only the parts that aren't zeros, in each of the
/// four ways there have been.
#[test]
fn tar_files_with_holes() {
    use crate::tar::Kind;
    let mut whole = vec![0u8; 3000];
    whole[1000..1005].copy_from_slice(b"hello");
    whole[2000..2003].copy_from_slice(b"end");
    let plain = [header("after", b'0', 1, &[]), padded(b"x")].concat();
    let pax = |records: &[&str], data: &[u8]| {
        let mut text = String::new();
        for r in records {
            let n = r.len() + 2;
            text += &format!("{} {r}\n", n + (n + 2).to_string().len());
        }
        [header("p", b'x', text.len(), &[]), padded(text.as_bytes()), header("GNUSparseFile.1/s", b'0', data.len(), &[]), padded(data), plain.clone()].concat()
    };
    let old = |data: &[u8], size: &[u8]| {
        let map = b"00000001750\x0000000000005\x0000000003720\x0000000000003\x0000000005670\x0000000000000\x00";
        [header("s", b'S', data.len(), &[(386, map), (483, size)]), padded(data), plain.clone()].concat()
    };
    let with_map = [padded(b"3\n1000\n5\n2000\n3\n3000\n0\n"), b"helloend".to_vec()].concat();
    let archives = [
        old(b"helloend", b"00000005670\0"),
        pax(&["GNU.sparse.name=s", "GNU.sparse.size=3000", "GNU.sparse.numblocks=2", "GNU.sparse.offset=1000", "GNU.sparse.numbytes=5", "GNU.sparse.offset=2000", "GNU.sparse.numbytes=3"], b"helloend"),
        pax(&["GNU.sparse.size=3000", "GNU.sparse.name=s", "GNU.sparse.map=1000,5,2000,3,3000,0"], b"helloend"),
        pax(&["GNU.sparse.major=1", "GNU.sparse.minor=0", "GNU.sparse.name=s", "GNU.sparse.realsize=3000"], &with_map),
    ];
    for a in archives {
        assert!(members(&a) == [("s".into(), Kind::File, whole.clone()), ("after".into(), Kind::File, b"x".to_vec())]);
    }
    // More than there is, or not in the file.
    for a in [old(b"helloen", b"00000005670\0"), old(b"helloend", b"00000000670\0")] {
        let mut a = &a[..];
        let mut r = crate::tar::Reader::new(&mut a);
        assert!(matches!(r.next(), Err(crate::tar::ReadError::Bad)));
        assert_eq!(r.next().unwrap().unwrap().path, "after");
    }
}

/// The header has only the start of a long name; if that ends in a slash it
/// is still a file. Names in Latin-1 stay different.
#[test]
fn tar_names() {
    use crate::tar::Kind;
    let long = format!("{}/{}", "d".repeat(99), "file");
    let a = [header("././@LongLink", b'L', long.len() + 1, &[]), padded(format!("{long}\0").as_bytes()), header(&long[..100], b'0', 1, &[]), padded(b"x"), header("old/", b'0', 0, &[]), header("", b'0', 0, &[(0, b"caf\xe9")])].concat();
    let m = members(&a);
    assert_eq!((m[0].0.as_str(), m[0].1), (long.as_str(), Kind::File));
    assert_eq!(m[1].1, Kind::Dir);
    assert_eq!(m[2].0, "café");
}
