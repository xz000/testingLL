# ggez 0.10.0 dependency patch

Library sources, the MIT license, README, and bundled runtime resources come
from the published ggez 0.10.0 crate, upstream commit
`aa9cd1db7ad6850c6bee87783a069db836f436ed`. Example targets and development
dependencies were omitted from the local manifest.

The local manifest pins ZIP 9.0.5 for the RustSec ZIP advisories, including
RUSTSEC-2026-0548, with support for the project's Rust 1.88 toolchain. WGPU
remains on 29. The ZIP filesystem uses the fallible central-directory name
iterator in ZIP 9. Invalid names propagate as a filesystem error.
Remove the workspace patch when a published ggez version meets the same
ZIP security baseline and passes the game regression checks.
