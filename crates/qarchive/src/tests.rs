//! Differential tests against the reference tools in MSYS2 (skipped when
//! they are not installed).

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
                crate::lzma::decode_alone(&comp).unwrap_or_else(|e| panic!("{name} {o:?}: {e}"))
            } else {
                crate::xz::decode(&comp, true).unwrap_or_else(|e| panic!("{name} {o:?}: {e}")).0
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
    let (out, infos) = crate::xz::decode(&cat, true).unwrap();
    assert_eq!(out, b"first\nsecond\n");
    assert_eq!(infos.len(), 2);
    // Corruption is detected.
    let mut bad = a.clone();
    let n = bad.len();
    bad[n / 2] ^= 0x55;
    assert!(crate::xz::decode(&bad, true).is_err());
}

fn xz_opts(level: u32, check: u8, threads: usize) -> crate::xz::EncodeOptions {
    crate::xz::EncodeOptions { lzma: crate::lzma_enc::Options::preset(level, false), check, threads, block_size: None, filters: Vec::new() }
}

#[test]
fn xz_encode_roundtrip_and_reference() {
    let xz = tool("xz");
    for (name, data) in samples() {
        for (level, check, threads) in [(0, 4, 1), (1, 1, 1), (6, 4, 1), (6, 10, 4), (9, 0, 1)] {
            let o = xz_opts(level, check, threads);
            let c = crate::xz::encode(&data, &o);
            let (d, _) = crate::xz::decode(&c, true).unwrap_or_else(|e| panic!("{name} -{level}: {e}"));
            assert!(d == data, "{name} -{level}: roundtrip differs");
            if let Some(xz) = &xz {
                // The reference decoder must accept it.
                let back = compress_with(xz, &["-dc"], &c);
                assert!(back == data, "{name} -{level}: xz -d output differs");
            }
        }
        let mut o = xz_opts(6, 4, 1);
        o.filters = vec![(crate::xz::FILTER_X86, Vec::new())];
        let c = crate::xz::encode(&data, &o);
        assert!(crate::xz::decode(&c, true).unwrap().0 == data, "{name} x86");
        let a = crate::xz::encode_alone(&data, &crate::lzma_enc::Options::preset(6, false));
        assert!(crate::lzma::decode_alone(&a).unwrap() == data, "{name} lzma alone");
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
        let c = crate::xz::encode(&data, &o);
        let ours = t.elapsed().as_secs_f64();
        let t = std::time::Instant::now();
        let d = crate::xz::decode(&c, true).unwrap().0;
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
        let (d, _) = crate::xz::decode(&data, true).unwrap();
        best = best.min(t.elapsed().as_secs_f64());
        n = d.len();
    }
    println!("decode: {} MB, best {best:.3}s = {:.0} MB/s", n >> 20, n as f64 / best / 1e6);
}

#[test]
fn crc64_combine_matches() {
    let data: Vec<u8> = (0..20_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    assert_eq!(crate::xz::crc64_parallel(&data), crate::xz::crc64(&data));
    for split in [0usize, 1, 7, 1000, 19_999_999] {
        let (a, b) = data.split_at(split);
        assert_eq!(crate::xz::crc64_combine(crate::xz::crc64(a), crate::xz::crc64(b), b.len() as u64), crate::xz::crc64(&data));
    }
    assert_eq!(crate::xz::crc64(b"123456789"), 0x995D_C9BB_DF19_39FA);
}

#[test]
fn bzip2_roundtrip_and_reference() {
    let bz = tool("bzip2");
    for (name, data) in samples() {
        for level in [1u32, 9] {
            let c = crate::bzip2::compress(&data, level);
            let d = crate::bzip2::decompress(&c).unwrap_or_else(|e| panic!("{name} -{level}: {e}"));
            assert!(d == data, "{name} -{level}: roundtrip differs");
            if let Some(bz) = &bz {
                assert!(compress_with(bz, &["-dc"], &c) == data, "{name} -{level}: bzip2 -d differs");
                let r = compress_with(bz, &["-c", &format!("-{level}")], &data);
                assert!(crate::bzip2::decompress(&r).unwrap() == data, "{name}: reference stream");
            }
        }
    }
    let mut bad = crate::bzip2::compress(b"hello hello hello world", 9);
    let n = bad.len();
    bad[n / 2] ^= 1;
    assert!(crate::bzip2::decompress(&bad).is_err());
}

#[test]
fn zstd_roundtrip_and_reference() {
    let zs = tool("zstd");
    assert_eq!(crate::zstd_enc::xxh64(b""), 0xEF46_DB37_51D8_E999);
    for (name, data) in samples() {
        for level in [1i32, 3, 19] {
            let c = crate::zstd::compress(&data, level);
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
    let (c, t) = time(&|| crate::bzip2::compress(&data, 9));
    let (_, dt) = time(&|| crate::bzip2::decompress(&c).unwrap());
    let mut line = format!("bzip2 -9: ours {:>10} B {:6.2}s (decode {:5.2}s)", c.len(), t, dt);
    if let Some(bz) = tool("bzip2") {
        let (r, rt) = time(&|| compress_with(&bz, &["-c", "-9"], &data));
        let (_, rdt) = time(&|| compress_with(&bz, &["-dc"], &r));
        line.push_str(&format!(" | ref {:>10} B {:6.2}s (decode {:5.2}s) | size {:+.1}%", r.len(), rt, rdt, (c.len() as f64 / r.len() as f64 - 1.0) * 100.0));
    }
    println!("{line}");
    for level in [3, 9] {
        let (c, t) = time(&|| crate::zstd::compress(&data, level));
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
        let c = crate::zstd_enc::compress_threads(&data, level, 8);
        assert!(crate::zstd::decompress(&c).unwrap() == data, "level {level}");
        if let Some(zs) = tool("zstd") {
            assert!(compress_with(&zs, &["-dcq"], &c) == data, "level {level}: zstd -d");
        }
    }
}
