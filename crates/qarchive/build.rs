//! Compiles the vendored C libraries (liblzma, zstd) into static libraries.
//!
//! The compiler: $CC, else clang-cl (on PATH, in LLVM's install folder or
//! the one Visual Studio ships), else MSVC's cl.exe. clang-cl is preferred:
//! liblzma's x86-64 assembly range decoder needs GCC/Clang inline asm.
//! Visual Studio is found through the installer's instance records, not
//! vswhere.

use std::path::{Path, PathBuf};
use std::process::Command;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

/// Visual Studio installation folders (installer instance records, then a
/// scan of the usual places), newest first.
fn vs_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let pdata = env("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    if let Ok(rd) = std::fs::read_dir(Path::new(&pdata).join(r"Microsoft\VisualStudio\Packages\_Instances")) {
        for e in rd.flatten() {
            let Ok(json) = std::fs::read_to_string(e.path().join("state.json")) else { continue };
            let Some(i) = json.find("\"installationPath\"") else { continue };
            let rest = &json[i + 18..];
            let Some(q) = rest.find('"') else { continue };
            let mut v = String::new();
            let mut esc = false;
            for c in rest[q + 1..].chars() {
                match (esc, c) {
                    (true, c) => {
                        v.push(c);
                        esc = false;
                    }
                    (false, '\\') => esc = true,
                    (false, '"') => break,
                    (false, c) => v.push(c),
                }
            }
            roots.push(PathBuf::from(v));
        }
    }
    for base in [env("ProgramFiles"), env("ProgramFiles(x86)")].into_iter().flatten() {
        if let Ok(rd) = std::fs::read_dir(Path::new(&base).join("Microsoft Visual Studio")) {
            for ver in rd.flatten() {
                if let Ok(rd2) = std::fs::read_dir(ver.path()) {
                    for ed in rd2.flatten() {
                        roots.push(ed.path());
                    }
                }
            }
        }
    }
    roots.retain(|r| r.join(r"VC\Tools\MSVC").is_dir());
    roots.sort();
    roots.dedup();
    roots.reverse();
    roots
}

/// Newest subdirectory (by name, numerically aware) of `dir` satisfying `ok`.
fn newest(dir: &Path, ok: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| ok(p)).collect();
    let key = |p: &PathBuf| -> Vec<u64> { p.file_name().unwrap_or_default().to_string_lossy().split('.').map(|x| x.parse().unwrap_or(0)).collect() };
    v.sort_by_key(key);
    v.pop()
}

struct Msvc {
    bin: PathBuf,
    include: Vec<PathBuf>,
}

fn msvc() -> Option<Msvc> {
    for root in vs_roots() {
        let Some(tools) = newest(&root.join(r"VC\Tools\MSVC"), |p| p.join(r"bin\Hostx64\x64\cl.exe").is_file()) else { continue };
        let mut include = vec![tools.join("include")];
        let kits = env("WindowsSdkDir").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10"));
        if let Some(sdk) = newest(&kits.join("Include"), |p| p.join(r"ucrt\stdio.h").is_file()) {
            for sub in ["ucrt", "um", "shared"] {
                include.push(sdk.join(sub));
            }
        }
        return Some(Msvc { bin: tools.join(r"bin\Hostx64\x64"), include });
    }
    None
}

fn crt_static() -> bool {
    env("CARGO_CFG_TARGET_FEATURE").is_some_and(|f| f.split(',').any(|x| x == "crt-static"))
}

fn on_path(exe: &str) -> Option<PathBuf> {
    let path = env("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file())
}

struct Toolchain {
    cc: PathBuf,
    clang: bool,
    lib: PathBuf,
    include: Vec<PathBuf>,
}

fn toolchain() -> Toolchain {
    let ms = msvc();
    // Headers: from the environment if a developer prompt set them (INCLUDE
    // may also hold just some libraries).
    let prompt = env("INCLUDE").is_some_and(|v| std::env::split_paths(&v).any(|d| d.join("vcruntime.h").is_file()));
    let include = if prompt { Vec::new() } else { ms.as_ref().map(|m| m.include.clone()).unwrap_or_default() };
    let ms_lib = ms.as_ref().map(|m| m.bin.join("lib.exe"));
    if let Some(cc) = env("CC") {
        let cc = PathBuf::from(cc);
        let clang = cc.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("clang"));
        let lib = cc.with_file_name("llvm-lib.exe");
        let lib = if clang && lib.is_file() { lib } else { ms_lib.clone().or_else(|| on_path("lib.exe")).unwrap_or_else(|| "lib.exe".into()) };
        return Toolchain { cc, clang, lib, include };
    }
    let mut clang_cands: Vec<PathBuf> = Vec::new();
    clang_cands.extend(on_path("clang-cl.exe"));
    if let Some(pf) = env("ProgramFiles") {
        clang_cands.push(Path::new(&pf).join(r"LLVM\bin\clang-cl.exe"));
    }
    for root in vs_roots() {
        clang_cands.push(root.join(r"VC\Tools\Llvm\x64\bin\clang-cl.exe"));
    }
    if let Some(cc) = clang_cands.into_iter().find(|p| p.is_file()) {
        let lib = cc.with_file_name("llvm-lib.exe");
        let lib = if lib.is_file() { lib } else { ms_lib.clone().unwrap_or_else(|| "lib.exe".into()) };
        return Toolchain { cc, clang: true, lib, include };
    }
    if let Some(m) = &ms {
        return Toolchain { cc: m.bin.join("cl.exe"), clang: false, lib: m.bin.join("lib.exe"), include };
    }
    let cc = on_path("cl.exe").expect("qarchive: no C compiler found (install Visual Studio's C++ tools or LLVM, or set CC)");
    let lib = cc.with_file_name("lib.exe");
    Toolchain { cc, clang: false, lib, include }
}

/// Compile `sources` (relative to `root`) and archive them as `name`.lib.
fn build_lib(tc: &Toolchain, name: &str, root: &Path, sources: &[&str], includes: &[PathBuf], defines: &[&str], out: &Path) {
    let obj_dir = out.join(format!("{name}-obj"));
    std::fs::create_dir_all(&obj_dir).unwrap();
    let mut objs = Vec::new();
    let jobs: Vec<(PathBuf, PathBuf)> = sources
        .iter()
        .map(|s| {
            let src = root.join(s);
            let obj = obj_dir.join(s.replace(['/', '\\'], "_").replace(".c", ".obj").replace(".S", ".obj"));
            objs.push(obj.clone());
            (src, obj)
        })
        .collect();
    let cpu = env("CARGO_ENCODED_RUSTFLAGS").and_then(|f| f.split('\x1f').filter_map(|w| w.trim_start_matches("-C").strip_prefix("target-cpu=")).last().map(|c| c.to_string()));
    let avx2 = env("CARGO_CFG_TARGET_FEATURE").is_some_and(|f| f.split(',').any(|f| f == "avx2"));
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if k >= jobs.len() {
                    break;
                }
                let (src, obj) = &jobs[k];
                let mut c = Command::new(&tc.cc);
                c.args(["/nologo", "/c", "/O2", "/W0", "/std:c11", "/utf-8"]);
                // clang-cl leaves the preprocessed .S where it runs.
                c.current_dir(&obj_dir);
                if env("QPSH_ASAN").is_some() {
                    c.arg("/fsanitize=address");
                }
                // Same C runtime as the Rust side (+crt-static: static).
                c.arg(if crt_static() { "/MT" } else { "/MD" });
                if tc.clang {
                    c.arg("/clang:-fno-strict-aliasing");
                }
                for d in defines {
                    c.arg(format!("/D{d}"));
                }
                for i in includes {
                    c.arg(format!("/I{}", i.display()));
                }
                // MSVC/SDK headers as system headers: clang-cl must find its
                // own intrinsics headers first.
                for i in &tc.include {
                    c.arg(format!("{}{}", if tc.clang { "/imsvc" } else { "/I" }, i.display()));
                }
                // zstd keeps its assembly and its hints about branches for
                // compilers that say they are GCC.
                if tc.clang && name == "qzstd" {
                    c.arg("/clang:-fgnuc-version=11.0");
                }
                // For the processor that the Rust side is for.
                match &cpu {
                    Some(cpu) if tc.clang => {
                        c.arg(format!("/clang:-march={cpu}"));
                    }
                    _ if !tc.clang && avx2 => {
                        c.arg("/arch:AVX2");
                    }
                    _ => {}
                }
                c.arg(format!("/Fo{}", obj.display())).arg(src);
                match c.output() {
                    Ok(o) if o.status.success() => {}
                    Ok(o) => failures.lock().unwrap().push(format!("{}:\n{}{}", src.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
                    Err(e) => failures.lock().unwrap().push(format!("{}: cannot run {}: {e}", src.display(), tc.cc.display())),
                }
            });
        }
    });
    let f = failures.into_inner().unwrap();
    if !f.is_empty() {
        panic!("qarchive: compiling {name} failed:\n{}", f.join("\n"));
    }
    let lib = out.join(format!("{name}.lib"));
    let mut c = Command::new(&tc.lib);
    c.arg("/nologo").arg(format!("/OUT:{}", lib.display())).args(&objs);
    let o = c.output().unwrap_or_else(|e| panic!("qarchive: cannot run {}: {e}", tc.lib.display()));
    if !o.status.success() {
        panic!("qarchive: archiving {name} failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
    println!("cargo:rustc-link-lib=static={name}");
}

const LZMA_SOURCES: &[&str] = &[
    "liblzma/check/check.c",
    "liblzma/check/crc32_fast.c",
    "liblzma/check/crc64_fast.c",
    "liblzma/check/sha256.c",
    "liblzma/common/block_util.c",
    "liblzma/common/common.c",
    "liblzma/common/easy_preset.c",
    "liblzma/common/filter_common.c",
    "liblzma/common/hardware_physmem.c",
    "liblzma/common/index.c",
    "liblzma/common/stream_flags_common.c",
    "liblzma/common/string_conversion.c",
    "liblzma/common/vli_size.c",
    "liblzma/common/hardware_cputhreads.c",
    "liblzma/common/outqueue.c",
    // Encoders.
    "liblzma/common/alone_encoder.c",
    "liblzma/common/block_buffer_encoder.c",
    "liblzma/common/block_encoder.c",
    "liblzma/common/block_header_encoder.c",
    "liblzma/common/easy_buffer_encoder.c",
    "liblzma/common/easy_encoder.c",
    "liblzma/common/easy_encoder_memusage.c",
    "liblzma/common/filter_buffer_encoder.c",
    "liblzma/common/filter_encoder.c",
    "liblzma/common/filter_flags_encoder.c",
    "liblzma/common/index_encoder.c",
    "liblzma/common/stream_buffer_encoder.c",
    "liblzma/common/stream_encoder.c",
    "liblzma/common/stream_flags_encoder.c",
    "liblzma/common/vli_encoder.c",
    "liblzma/common/stream_encoder_mt.c",
    "liblzma/simple/simple_encoder.c",
    "liblzma/lzma/lzma_encoder.c",
    "liblzma/lzma/lzma_encoder_optimum_fast.c",
    "liblzma/lzma/lzma_encoder_optimum_normal.c",
    "liblzma/lz/lz_encoder.c",
    "liblzma/lz/lz_encoder_mf.c",
    "liblzma/rangecoder/price_table.c",
    "liblzma/lzma/fastpos_table.c",
    "liblzma/lzma/lzma2_encoder.c",
    "liblzma/delta/delta_encoder.c",
    // Decoders.
    "liblzma/common/alone_decoder.c",
    "liblzma/common/auto_decoder.c",
    "liblzma/common/block_buffer_decoder.c",
    "liblzma/common/block_decoder.c",
    "liblzma/common/block_header_decoder.c",
    "liblzma/common/easy_decoder_memusage.c",
    "liblzma/common/file_info.c",
    "liblzma/common/filter_buffer_decoder.c",
    "liblzma/common/filter_decoder.c",
    "liblzma/common/filter_flags_decoder.c",
    "liblzma/common/index_decoder.c",
    "liblzma/common/index_hash.c",
    "liblzma/common/stream_buffer_decoder.c",
    "liblzma/common/stream_decoder.c",
    "liblzma/common/stream_flags_decoder.c",
    "liblzma/common/vli_decoder.c",
    "liblzma/common/stream_decoder_mt.c",
    "liblzma/simple/simple_decoder.c",
    "liblzma/lzma/lzma_decoder.c",
    "liblzma/lz/lz_decoder.c",
    "liblzma/lzma/lzma2_decoder.c",
    "liblzma/delta/delta_decoder.c",
    // Shared.
    "liblzma/lzma/lzma_encoder_presets.c",
    "liblzma/delta/delta_common.c",
    "liblzma/simple/simple_coder.c",
    "liblzma/simple/x86.c",
    "liblzma/simple/powerpc.c",
    "liblzma/simple/ia64.c",
    "liblzma/simple/arm.c",
    "liblzma/simple/armthumb.c",
    "liblzma/simple/arm64.c",
    "liblzma/simple/sparc.c",
    "liblzma/simple/riscv.c",
    "common/tuklib_cpucores.c",
    "common/tuklib_physmem.c",
];

const LZMA_DEFINES: &[&str] = &[
    "NDEBUG",
    "LZMA_API_STATIC",
    "HAVE_STDBOOL_H",
    "HAVE__BOOL",
    "HAVE_STDINT_H",
    "HAVE_INTTYPES_H",
    "HAVE_CHECK_CRC32",
    "HAVE_CHECK_CRC64",
    "HAVE_CHECK_SHA256",
    "MYTHREAD_VISTA",
    "HAVE_ENCODERS",
    "HAVE_DECODERS",
    "HAVE_ENCODER_LZMA1",
    "HAVE_ENCODER_LZMA2",
    "HAVE_ENCODER_X86",
    "HAVE_ENCODER_POWERPC",
    "HAVE_ENCODER_IA64",
    "HAVE_ENCODER_ARM",
    "HAVE_ENCODER_ARMTHUMB",
    "HAVE_ENCODER_ARM64",
    "HAVE_ENCODER_SPARC",
    "HAVE_ENCODER_RISCV",
    "HAVE_ENCODER_DELTA",
    "HAVE_DECODER_LZMA1",
    "HAVE_DECODER_LZMA2",
    "HAVE_DECODER_X86",
    "HAVE_DECODER_POWERPC",
    "HAVE_DECODER_IA64",
    "HAVE_DECODER_ARM",
    "HAVE_DECODER_ARMTHUMB",
    "HAVE_DECODER_ARM64",
    "HAVE_DECODER_SPARC",
    "HAVE_DECODER_RISCV",
    "HAVE_DECODER_DELTA",
    "HAVE_MF_HC3",
    "HAVE_MF_HC4",
    "HAVE_MF_BT2",
    "HAVE_MF_BT3",
    "HAVE_MF_BT4",
    "TUKLIB_SYMBOL_PREFIX=lzma_",
    "HAVE_IMMINTRIN_H",
    "HAVE__MM_MOVEMASK_EPI8",
    "HAVE_USABLE_CLMUL",
    // x86-64: word-at-a-time compares and reads (upstream's CMake does this).
    "TUKLIB_FAST_UNALIGNED_ACCESS",
];

/// Extra liblzma defines for GCC/Clang compilers.
const LZMA_DEFINES_CLANG: &[&str] = &["HAVE___BUILTIN_BSWAPXX", "HAVE___BUILTIN_ASSUME_ALIGNED"];

const ZSTD_SOURCES: &[&str] = &[
    "lib/common/debug.c",
    "lib/common/entropy_common.c",
    "lib/common/error_private.c",
    "lib/common/fse_decompress.c",
    "lib/common/pool.c",
    "lib/common/threading.c",
    "lib/common/xxhash.c",
    "lib/common/zstd_common.c",
    "lib/compress/fse_compress.c",
    "lib/compress/hist.c",
    "lib/compress/huf_compress.c",
    "lib/compress/zstd_compress.c",
    "lib/compress/zstd_compress_literals.c",
    "lib/compress/zstd_compress_sequences.c",
    "lib/compress/zstd_compress_superblock.c",
    "lib/compress/zstd_double_fast.c",
    "lib/compress/zstd_fast.c",
    "lib/compress/zstd_lazy.c",
    "lib/compress/zstd_ldm.c",
    "lib/compress/zstd_opt.c",
    "lib/compress/zstd_preSplit.c",
    "lib/compress/zstdmt_compress.c",
    "lib/decompress/huf_decompress.c",
    "lib/decompress/zstd_ddict.c",
    "lib/decompress/zstd_decompress.c",
    "lib/decompress/zstd_decompress_block.c",
];

/// The Huffman decoder's loops for processors with BMI2.
const ZSTD_ASM: &str = "lib/decompress/huf_decompress_amd64.S";

// Legacy formats (before v0.8) are not decoded.
const ZSTD_DEFINES: &[&str] = &["NDEBUG", "ZSTD_MULTITHREAD", "ZSTD_LEGACY_SUPPORT=0", "XXH_NAMESPACE=ZSTD_"];

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rustc-link-search=native={}", out.display());
    let tc = toolchain();
    let lz = manifest.join("vendor").join("liblzma");
    let inc: Vec<PathBuf> = ["liblzma/api", "liblzma/common", "liblzma/check", "liblzma/lz", "liblzma/rangecoder", "liblzma/lzma", "liblzma/delta", "liblzma/simple", "common"].iter().map(|d| lz.join(d)).collect();
    let mut defs: Vec<&str> = LZMA_DEFINES.to_vec();
    if tc.clang {
        defs.extend_from_slice(LZMA_DEFINES_CLANG);
    }
    build_lib(&tc, "qlzma", &lz, LZMA_SOURCES, &inc, &defs, &out);
    let zs = manifest.join("vendor").join("zstd");
    let zinc: Vec<PathBuf> = ["lib", "lib/common"].iter().map(|d| zs.join(d)).collect();
    let mut sources = ZSTD_SOURCES.to_vec();
    if tc.clang && env("CARGO_CFG_TARGET_ARCH").as_deref() == Some("x86_64") {
        sources.push(ZSTD_ASM);
    }
    build_lib(&tc, "qzstd", &zs, &sources, &zinc, ZSTD_DEFINES, &out);
}
