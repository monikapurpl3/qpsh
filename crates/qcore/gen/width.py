# Generate qcore/src/width.rs: terminal column widths (wcwidth rules).
import unicodedata as u
def width(cp):
    if cp == 0: return 0
    if cp < 0x20 or 0x7f <= cp < 0xa0: return 0
    if cp == 0xad: return 1
    if 0x1160 <= cp <= 0x11ff or 0xd7b0 <= cp <= 0xd7ff: return 0   # Hangul jamo medial/final
    if cp == 0x200b: return 0
    c = chr(cp)
    cat = u.category(c)
    if cat in ('Mn', 'Me', 'Cf'): return 0
    if 0xd800 <= cp <= 0xdfff: return 1
    if u.east_asian_width(c) in ('W', 'F'): return 2
    # Unassigned code points in the wide planes are wide (as glibc).
    if cat == 'Cn' and (0x20000 <= cp <= 0x2fffd or 0x30000 <= cp <= 0x3fffd): return 2
    return 1
zero, wide = [], []
def add(lst, a, b):
    if lst and lst[-1][1] + 1 == a: lst[-1][1] = b
    else: lst.append([a, b])
for cp in range(0xa0, 0x110000):
    w = width(cp)
    if w == 0: add(zero, cp, cp)
    elif w == 2: add(wide, cp, cp)
def fmt(name, lst):
    rows = ',\n'.join('    (0x%X, 0x%X)' % (a, b) for a, b in lst)
    return 'static %s: &[(u32, u32)] = &[\n%s,\n];\n' % (name, rows)
out = '''//! Terminal column widths of characters, as wcwidth(3): East Asian Wide
//! and Fullwidth characters take two columns; combining marks, format
//! characters and Hangul medial/final jamo take none; control characters
//! none. Generated from Unicode %s data by
//! `python crates/qcore/gen/width.py`.

/// Columns `c` takes in a terminal.
pub fn char_width(c: char) -> usize {
    let u = c as u32;
    if u < 0x7f {
        return (u >= 0x20) as usize;
    }
    if u < 0xa0 {
        return 0;
    }
    if in_table(ZERO, u) {
        0
    } else if in_table(WIDE, u) {
        2
    } else {
        1
    }
}

/// Columns a string takes (escape sequences are not interpreted).
pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn in_table(t: &[(u32, u32)], u: u32) -> bool {
    t.binary_search_by(|&(a, b)| {
        if b < u {
            std::cmp::Ordering::Less
        } else if a > u {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

''' % u.unidata_version
out += fmt('ZERO', zero) + '\n' + fmt('WIDE', wide)
import os
open(os.path.join(os.path.dirname(__file__), '..', 'src', 'width.rs'), 'w', encoding='utf-8', newline='\n').write(out)
print(len(zero), len(wide))
