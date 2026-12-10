#!/usr/bin/env python3
"""Exercise the actual deferred-writeback state transitions in mesa.patch.

This is a CPU state-machine regression, not a Vulkan or driver execution test.
"""
import pathlib
import re
import subprocess
import sys
import tempfile

root = pathlib.Path(__file__).resolve().parents[1]
patch = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else root / "patches/mesa.patch"
post = "\n".join(line[1:] for line in patch.read_text().splitlines()
                 if (line.startswith("+") and not line.startswith("+++")) or line.startswith(" "))


def take(pattern):
    found = re.findall(pattern, post, re.MULTILINE | re.DOTALL)
    if len(found) != 1:
        raise RuntimeError(f"expected exactly one production fragment: {pattern!r}, got {len(found)}")
    return found[0]


mark_tail = take(r"(static void\nradv_amdgpu_cs_mark_l2_wb_tail\(.*?\n\})")
mark_flags = take(r"(static void\nradv_amdgpu_cs_mark_l2_wb_flags\(.*?\n\})")
unchain = take(r"^[ \t]*(acs->chain_rb_wb_dirty = [^;]+;)")
chain_guard = take(r"(const bool incoming_rb_wb = acs->chain_rb_wb_dirty;\n\s*if \(incoming_rb_wb && next_acs->needs_pre_rb_l2_wb\)\n\s*return false;)")
chain_next = take(r"(next_acs->chain_rb_wb_dirty =\s*[^;]+;)")
count_pass = take(r"(if \(c->needs_l2_wb_tail\)\n\s*need_l2_wb = true;\n\s*if \(c->[^)]*\) \{\n\s*pending_rb_wb = true;\n\s*need_l2_wb = true;\n\s*\} else if \(c->clears_rb_l2_wb\) \{\n\s*pending_rb_wb = false;\n\s*\})")
insert_pass = take(r"(if \(c->[^)]*\)\n\s*p_rb_wb = true;\n\s*else if \(c->clears_rb_l2_wb\)\n\s*p_rb_wb = false;)")

end_cb = take(r"(const bool can_defer_l2_wb =.*?)(?=\n\s*/\* Since NGG)")

source = r"""
#include <stdbool.h>
#include <stdio.h>
#include <stdint.h>
struct radv_amdgpu_cs {
    bool needs_l2_wb_tail, leaves_rb_l2_wb, needs_pre_rb_l2_wb;
    bool clears_rb_l2_wb, chain_rb_wb_dirty;
};
struct ac_cmdbuf { struct radv_amdgpu_cs cs; };
static struct radv_amdgpu_cs *radv_amdgpu_cs(struct ac_cmdbuf *cs) { return &cs->cs; }
""" + mark_tail + "\n" + mark_flags + r"""
static void unchain(struct radv_amdgpu_cs *acs) { """ + unchain + r""" }
static bool chain(struct radv_amdgpu_cs *acs, struct radv_amdgpu_cs *next_acs) {
""" + chain_guard + "\n" + chain_next + r"""
    return true;
}
static bool count_pass(struct radv_amdgpu_cs *c, bool pending_rb_wb, bool *tail) {
    bool need_l2_wb = false;
""" + count_pass + r"""
    *tail = need_l2_wb;
    return pending_rb_wb;
}
static bool insert_pass(struct radv_amdgpu_cs *c, bool p_rb_wb) {
""" + insert_pass + r"""
    return p_rb_wb;
}
#define GFX10 10
#define VK_COMMAND_BUFFER_LEVEL_PRIMARY 0
#define AC_BARRIER_INV_L2 1u
#define AC_BARRIER_WB_L2 2u
static unsigned end_cb_flush(bool gfx10, bool system_scope, bool tail, bool flags,
                             bool primary, bool gang, bool rb, bool buf, unsigned initial) {
    struct { struct { unsigned gfx_level; bool cp_sdma_ge_use_system_memory_scope; } info; }
        pdev_data = {{gfx10 ? 10u : 9u, system_scope}};
    const __typeof__(pdev_data) *pdev = &pdev_data;
    struct { bool cs_mark_l2_wb_tail, cs_mark_l2_wb_flags; } ws = {tail, flags};
    struct { __typeof__(ws) *ws; } device_data = {&ws};
    const __typeof__(device_data) *device = &device_data;
    struct {
        struct { unsigned level; } vk;
        struct { bool cs; } gang;
        struct { bool l2_wb_pending, l2_buf_wb_pending; unsigned flush_bits; } state;
    } cb = {{primary ? 0u : 1u}, {gang}, {rb, buf, initial}};
    __typeof__(cb) *cmd_buffer = &cb;
""" + end_cb + r"""
    return cb.state.flush_bits;
}
static unsigned checks, failures;
#define CHECK(expr) do { ++checks; if (!(expr)) { ++failures; \
    fprintf(stderr, "REGRESSION: line %d: %s\n", __LINE__, #expr); } } while (0)
int main(void) {
    struct ac_cmdbuf producer = {0}, consumer = {0};
    radv_amdgpu_cs_mark_l2_wb_tail(&producer);
    CHECK(producer.cs.needs_l2_wb_tail);
    CHECK(producer.cs.chain_rb_wb_dirty);
    radv_amdgpu_cs_mark_l2_wb_flags(&producer, false, false, false);
    CHECK(producer.cs.chain_rb_wb_dirty);
    producer.cs.chain_rb_wb_dirty = false;
    unchain(&producer.cs);
    CHECK(producer.cs.chain_rb_wb_dirty);
    consumer.cs.needs_pre_rb_l2_wb = true;
    CHECK(!chain(&producer.cs, &consumer.cs));

    /* every combination of incoming, buffer-tail, RB-tail and local flush */
    for (unsigned bits = 0; bits < 16; ++bits) {
        struct radv_amdgpu_cs a = {0}, b = {0};
        a.chain_rb_wb_dirty = (bits & 1) != 0;
        b.needs_l2_wb_tail = (bits & 2) != 0;
        b.leaves_rb_l2_wb = (bits & 4) != 0;
        b.clears_rb_l2_wb = (bits & 8) != 0;
        const bool leaves = b.needs_l2_wb_tail || b.leaves_rb_l2_wb;
        const bool expected = leaves || (a.chain_rb_wb_dirty && !b.clears_rb_l2_wb);
        bool tail = false;
        CHECK(chain(&a, &b));
        CHECK(b.chain_rb_wb_dirty == expected);
        CHECK(count_pass(&b, a.chain_rb_wb_dirty, &tail) == expected);
        CHECK(tail == leaves);
        CHECK(insert_pass(&b, a.chain_rb_wb_dirty) == expected);
        struct radv_amdgpu_cs target = {.needs_pre_rb_l2_wb = true};
        CHECK(chain(&b, &target) == !expected);
    }
    /* secondary and gang buffers cannot export a reliable submit tail */
    for (unsigned bits = 0; bits < 512; ++bits) {
        const bool gfx10 = bits & 1, system_scope = bits & 2;
        const bool tail = bits & 4, flags = bits & 8;
        const bool primary = bits & 16, gang = bits & 32;
        const bool rb = bits & 64, buf = bits & 128;
        const unsigned initial = bits & 256 ? AC_BARRIER_INV_L2 : 0;
        const bool exportable = gfx10 && !system_scope && primary && !gang;
        const bool local = rb ? !(exportable && flags) : buf && !(exportable && tail);
        const unsigned expected = initial ? initial : local ? AC_BARRIER_WB_L2 : 0;
        CHECK(end_cb_flush(gfx10, system_scope, tail, flags, primary, gang, rb, buf, initial) == expected);
    }
    printf("deferred GL2 production fragments: %u checks, %u failures\n", checks, failures);
    return failures ? 10 : 0;
}
"""

with tempfile.TemporaryDirectory() as tmp:
    path = pathlib.Path(tmp) / "test.c"
    exe = pathlib.Path(tmp) / "test"
    path.write_text(source)
    subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", str(path), "-o", str(exe)], check=True)
    sys.exit(subprocess.run([str(exe)]).returncode)
