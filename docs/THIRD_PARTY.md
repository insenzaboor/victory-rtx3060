# Third-party code

VIctory is licensed under GPL-3.0-or-later (`LICENSE`). Code taken from other
projects is listed here, with its license and where it is. Each such file
names its origin (repository and commit) in its header. Commits taken whole
from other forks of VIctory name the commit and its author in their message
and are not repeated here.

| Source | License | What | Where |
|---|---|---|---|
| [XCL](https://github.com/xcl-dev/xcl), `crates/xcl/src/hle/d3d12x/uma_driver.rs` at commit `06f90c198` (as written in `f2248f068` by Kalmarv and `f78e05bcc` by Prime1997) | GPL-3.0-or-later (from `06f90c198`, "Docs: relicense XCL to GPL-3.0-or-later"; GPL-2.0-only before it, from which nothing was taken). Copyright the XCL contributors. | Memory remade as a driver `CUSTOM` write-back L0 heap mapped at its own address: the snapshot of written pages, the release, the grooming of free address space so the driver's mapping lands in the hole, the write-watched heap, the restore; and its tests (the failed write watch, the failed restore, the grooming for a window under 1 GiB) | `crates/victory-gpu/src/uma_driver.rs` (`VICTORY_UMA_DRIVER`) |
| [XCL](https://github.com/xcl-dev/xcl), `crates/xcl/src/hle/d3d12x/sparse.rs` at commit `54225f58` on its `nvidia-dev` branch, a descendant of `d1be8103` (that branch's cherry-pick of `06f90c198`, "Docs: relicense XCL to GPL-3.0-or-later") | GPL-3.0-or-later (checked at `54225f58`: `LICENSE` is the GPL version 3 text, `Cargo.toml` says `GPL-3.0-or-later`). Copyright the XCL contributors. | The 64-byte chunk hash (`hash_words`, `read_chunk_words`, `chunk_hash`; afaf413f by raylitebull), the joining of runs (`push_run`), the scan for chunks that differ from what a tile was sent (`changed_chunks`, here `send_chunks`), and the lock a submit takes first (`XCL_SUBMIT_LOCK_FIRST`, 3c1a475a by theaustinayers: `lock_first`, `lock_in_turn`); the model of one card tile per page that views follow (`State::mirrors`, `retarget`, `remap_mirrors`; `XCL_SPARSE_LAZY`, d24b4250 by Prime1997) | `crates/victory-gpu/src/pagetile.rs` (`VICTORY_PAGE_TILES`, `VICTORY_SUBMIT_LOCK_FIRST`) |

The license was checked at `06f90c198`: its `LICENSE` is the GPL version 3
text, its `Cargo.toml` says `GPL-3.0-or-later`, and the ported file carries
no header of its own (no other notice to keep). The same holds for `sparse.rs` at `54225f58`.
