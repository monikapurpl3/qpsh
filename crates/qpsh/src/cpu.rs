//! Does this processor have what the compiler was told it has? A build for
//! another one (x86-64-v3 on a PC without AVX2, or `target-cpu=native` of a
//! newer PC) would end at its first unknown instruction, without a word.

use std::arch::x86_64::{__cpuid_count, _xgetbv};

/// What this build uses, and where CPUID says so: leaf, subleaf, register
/// (EAX to EDX), bit.
const USED: &[(bool, &str, u32, u32, usize, u32)] = &[
    (cfg!(target_feature = "sse4.2"), "SSE4.2", 1, 0, 2, 20),
    (cfg!(target_feature = "popcnt"), "POPCNT", 1, 0, 2, 23),
    (cfg!(target_feature = "aes"), "AES", 1, 0, 2, 25),
    (cfg!(target_feature = "pclmulqdq"), "PCLMULQDQ", 1, 0, 2, 1),
    (cfg!(target_feature = "movbe"), "MOVBE", 1, 0, 2, 22),
    (cfg!(target_feature = "avx"), "AVX", 1, 0, 2, 28),
    (cfg!(target_feature = "fma"), "FMA", 1, 0, 2, 12),
    (cfg!(target_feature = "avx2"), "AVX2", 7, 0, 1, 5),
    (cfg!(target_feature = "bmi1"), "BMI1", 7, 0, 1, 3),
    (cfg!(target_feature = "bmi2"), "BMI2", 7, 0, 1, 8),
    (cfg!(target_feature = "adx"), "ADX", 7, 0, 1, 19),
    (cfg!(target_feature = "sha"), "SHA", 7, 0, 1, 29),
    (cfg!(target_feature = "gfni"), "GFNI", 7, 0, 2, 8),
    (cfg!(target_feature = "vaes"), "VAES", 7, 0, 2, 9),
    (cfg!(target_feature = "vpclmulqdq"), "VPCLMULQDQ", 7, 0, 2, 10),
    (cfg!(target_feature = "avxvnni"), "AVX-VNNI", 7, 1, 0, 4),
    (cfg!(target_feature = "avx512f"), "AVX-512", 7, 0, 1, 16),
    (cfg!(target_feature = "lzcnt"), "LZCNT", 0x8000_0001, 0, 2, 5),
];

/// The first instruction set this build needs and this PC doesn't have.
fn missing() -> Option<&'static str> {
    let ask = |leaf: u32, sub: u32| {
        let r = __cpuid_count(leaf, sub);
        [r.eax, r.ebx, r.ecx, r.edx]
    };
    let highest = ask(0, 0)[0];
    for &(used, name, leaf, sub, reg, bit) in USED {
        if used && ((leaf < 0x8000_0000 && leaf > highest) || ask(leaf, sub)[reg] >> bit & 1 == 0) {
            return Some(name);
        }
    }
    // Windows has to keep the wide registers too.
    // SAFETY: XGETBV exists if OSXSAVE is set.
    if cfg!(target_feature = "avx") && (ask(1, 0)[2] >> 27 & 1 == 0 || unsafe { _xgetbv(0) } & 6 != 6) {
        return Some("AVX");
    }
    None
}

/// Say so and end if this build can't run here.
pub fn check() {
    if let Some(name) = missing() {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            format!("qpsh: this copy was built for processors with {name}, which this one doesn't have.\nBuild qpsh on this PC: https://github.com/monikapurpl3/qpsh/wiki/Installing\n").as_bytes(),
        );
        std::process::exit(126);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn runs_here() {
        // The tests are built for x86-64-v3, or for this PC.
        assert_eq!(super::missing(), None);
    }
}
