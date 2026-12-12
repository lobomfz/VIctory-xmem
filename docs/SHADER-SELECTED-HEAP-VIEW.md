# Selected buffer view stride and format

Indexed heap-buffer loads selected by SCC or a scalar control-flow join failed to translate on
`8cb811ba` with “a structured buffer of unknown stride.” The translator now resolves the
descriptor index first and reads the stride and format from the selected slot. The lookup
works with both the host stride table and xmem descriptor records. The change adapts
ExzoTikStyle’s approach to xmem’s descriptor lowering. [larp #5970](https://github.com/gamingwithhomie/larp/pull/5970)

With Fedora Wine 11.22 Staging and RADV 26.3.1 on an RX 7800 XT, exact D3D12 readbacks passed
for both arms of each selector with 8-byte and 12-byte strides, and with UINT and FLOAT typed
views. The native shader suite passed 316 tests with four ignored.
After rebasing onto `f2029622`, the eight Radeon readbacks passed again and the native suite
passed 334 tests with four ignored. The rebased translator uses cache revision 21.

The four-worker shader audit compared 475 saved porch inputs and 22 selected hot shaders
with records enabled and direct V# and T# disabled. All compiled with identical DXIL and
binding metadata. The rendering fix is verified by the exact readback fixtures.
