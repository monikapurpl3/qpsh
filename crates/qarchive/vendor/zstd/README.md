# zstd (vendored)

The Zstandard library from zstd 1.5.7 (git tag v1.5.7,
https://github.com/facebook/zstd), BSD license (see LICENSE). Only the
library's C sources are here (`lib/common`, `lib/compress`,
`lib/decompress` and the public headers). `crates/qarchive/build.rs`
compiles them directly; no upstream build scripts are used.
