# Write-combined title pools in system RAM

`VICTORY_WC_POOLS_RAM=1` starts write-combined title allocations in
system RAM and skips the VRAM promotion on a physical pool's first
write-combined mapping. The title's mapping flags stay intact. The
option turns on automatically when the host reports at least 18 GiB
of total physical RAM. Set `0` for the usual placement policy or `1`
to select RAM placement explicitly. Hosts below the threshold or
with an unavailable memory reading use the usual placement policy
when the setting is unset. `VICTORY_PAGES=1` still allows eligible
pages to migrate later.

The same-executable comparison used the allocation change on xmem
`8ee35728`, benchmark build `18b87423`, and the same porch save. The
RX 7800 XT and Ryzen 7 3700X ran Fedora Wine 11.22 Staging with patched
RADV 26.3.1 and vkd3d-proton 3.2.0. Both arms used four list workers and
the 120-second Series X `nort` benchmark at 1080p with FSR 3.1.6 Quality.
Frame generation was off.

| Measure | RAM placement off | RAM placement on |
| --- | ---: | ---: |
| Actual world FPS over 120 seconds | 17.11 | 27.76 |
| 1% low FPS | 12.3 | 19.4 |
| Slowest rolling 10 seconds, FPS | 12.7 | 19.7 |
| FPS at 5,500–6,250 draws/frame | 18.09 | 30.06 |
| Relay CPU ms/frame | 11.936 | 3.074 |
| List CPU ms/frame, summed over four workers | 140.777 | 74.435 |
| VRAM occupied by title pools, MiB | 3,113 | 0 |
| Counted reads through mapped VRAM, cumulative MiB | 438 | 0 |
| Peak process GTT, MiB | 10,255 | 12,800 |
| Late median GPU core clock, MHz | 1,290 | 2,465 |

Both runs rendered the porch and had clear GPU kernel logs. The default
and RAM arms logged zero and one first use pipeline misses during scoring,
respectively. The physical pool fixture verified CPU and GPU bytes under
Wine with page movement off and on. An archived tuned build repeated at
27.98 FPS in the same session.
[Benchmark discussion on PR #823](https://github.com/lobomfz/VIctory-xmem/pull/823#issuecomment-7621264913)

## Repeat on xmem f2029622

The same four-worker benchmark and save were repeated with the
refreshed Mesa and vkd3d patches. Benchmark build `b163cbf2` used
the allocation change in all three runs. Only
`VICTORY_WC_POOLS_RAM` changed between arms.

| Measure | RAM before | Default placement | RAM after |
| --- | ---: | ---: | ---: |
| Actual world FPS over 120 seconds | 24.27 | 15.76 | 23.97 |
| 1% low FPS | 16.1 | 11.5 | 15.7 |
| Slowest rolling 10 seconds, FPS | 17.2 | 11.5 | 17.2 |
| FPS at 5,500–6,250 draws/frame | 26.40 | 16.74 | 26.42 |
| Counted reads through mapped VRAM, cumulative MiB | 0 | 721 | 0 |
| Peak process GTT, MiB | 12,788 | 10,255 | 12,812 |
| Late median GPU core clock, MHz | 2,515 | 1,666 | 2,536 |
| Late median GPU memory clock, MHz | 456 | 456 | 456 |

All three runs rendered the porch, hit zero in-world pipeline
misses, and had clear GPU kernel logs. On the rebased PR, the
default policy test passed each 18 GiB threshold and override
case. With the placement variable unset, both Radeon pool
fixtures verified CPU writes and GPU readback, with page
movement off and on.
