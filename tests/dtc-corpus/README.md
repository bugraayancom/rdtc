# Test sources from dtc

The files in this directory come from the `tests/` directory of the reference
device tree compiler, <https://git.kernel.org/pub/scm/utils/dtc/dtc.git>,
version 1.8.1 (commit 8f48565e5cfedc74d3f7512f1e0188e9d85dc1de). They are
unmodified.

They are **not** covered by the MIT/Apache-2.0 licence of the rest of this
repository. `README.license`, `GPL` and `BSD-2-Clause` are the upstream licence
files. 19 of the sources carry their own `GPL-2.0+` tag; the others have none.
Upstream states that dtc is GPL and that libfdt is dual-licensed under GPL and
BSD-2-Clause, and does not say which applies to each test file, so treat the
directory as GPL.

Nothing here is compiled into, or packaged with, the `rdtc` crates.
