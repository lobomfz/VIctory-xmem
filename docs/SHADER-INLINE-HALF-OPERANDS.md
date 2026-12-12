# Inline floats in 16-bit integer shader operands

The GFX10 inline encoding for `1.0` supplies the dword `0x3f800000` to a
16-bit integer instruction. Word selection then reads `0x0000` or `0x3f80`.
An f16 instruction reads `0x3c00` from its low word. Use the same dword
decoding already used by the packed integer path for unpacked integer
arithmetic, integer comparisons and conversions from i16 and u16.
[LLVM's AMDGPU inline encoding implementation](https://llvm.org/docs/doxygen/AMDGPUBaseInfo_8cpp_source.html)

Adapted from s3lverd's change in larp. [Original implementation](https://github.com/larpcity/larp/pull/4916)

## Verification

Three focused DXIL readback tests failed on the RX 7800 XT with the
unmodified translator under Fedora Wine and patched RADV.

| Test input | Before | Expected and observed after |
| --- | ---: | ---: |
| Add low word of inline `1.0` to 3 | `0x3c03` | `0x0003` |
| Compare low word of inline `1.0` with integer zero | `0` | `1` |
| Convert low word of inline `1.0` from u16 to f16 | `0x7380` | `0x0000` |

The three corrected tests passed all nine hardware readbacks, including
high-word selection, an unequal comparison, signed conversion and an
f16 arithmetic control. The portable shader suite passed 335 tests with
four ignored. The kernel GPU log was clear.

The change advances `FORK_TRANSLATOR_REVISION` to 21 so cached shaders
are rebuilt with the correct operand values.
