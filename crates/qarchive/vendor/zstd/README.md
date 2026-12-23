# zstd (vendored)

The Zstandard library from zstd 1.6.0 (the release's
zstd-1.6.0.tar.gz, https://github.com/facebook/zstd), BSD license (see LICENSE). Only the
library's sources are here (`lib/common`, `lib/compress`,
`lib/decompress` and the public headers). `crates/qarchive/build.rs`
compiles them directly; no upstream build scripts are used.
