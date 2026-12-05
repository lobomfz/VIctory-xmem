"""Independent memory images for the production-translated guest-page fixtures."""
import argparse
from pathlib import Path
import struct
import sys

if __package__:
    from .common import atomic_json, digest, new_output
else:
    from common import atomic_json, digest, new_output


FIXTURES = {
    'guest_pages': ('95c52f881f964ea0ce3b5c35ac03a9b875577928252e4f454dd51a3fc428ce75', (0, 8, 24, 8)),
    'guest_pages_crossing': ('de2bee00ef21fb3b75ffa096c2fdd7aa80cf6a212e7586ac370ac8a2fc4bcc03', (0, -4, 24, 8)),
}
PAGE_BYTES = 65536
FIRST_PAGE = 4 << 16
LANES = 32


def memory_images(groups, offsets):
    if type(groups) is not int or not 1 <= groups <= 128:
        raise ValueError('guest-page group count must be 1..128')
    # Guard the unused bytes, including the preceding page and the trailing page.
    initial = bytearray(b'\xA5' * ((groups + 2) * PAGE_BYTES))
    expected = initial.copy()
    touched = set()
    for group in range(groups):
        for lane in range(LANES):
            record = (group + 1) * PAGE_BYTES + lane * 64
            for offset in offsets:
                address = record + offset
                if address not in touched:
                    value = 0xC4050000 ^ (address * 257 & 0xFFFFFFFF)
                    struct.pack_into('<I', initial, address, value)
                    struct.pack_into('<I', expected, address, value)
                    touched.add(address)
                value, = struct.unpack_from('<I', expected, address)
                struct.pack_into('<I', expected, address, (value + 1) & 0xFFFFFFFF)
    return initial, expected


def write_fixture(guest, out, fixture, groups):
    guest_hash, offsets = FIXTURES[fixture]
    if digest(guest) != guest_hash:
        raise ValueError('guest shader does not match the reviewed page fixture')
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from bench import PROTOCOL

    before, after = memory_images(groups, offsets)
    out = new_output(out)
    directory = bytearray((FIRST_PAGE + groups + 2) * 8)
    # Copy 1 holds the checked pages. Copy 0 is a separate, unchanged null view.
    for page in range(groups + 1):
        struct.pack_into('<II', directory, (FIRST_PAGE + page) * 8, 1, page * PAGE_BYTES)
    for name, data in (
        ('pages.bin', before), ('expected.bin', after), ('directory.bin', directory),
        ('user.bin', bytes(16)), ('faults.bin', bytes(4096 * 4)), ('null.bin', bytes(PAGE_BYTES)),
    ):
        (out / name).write_bytes(data)
    manifest = {
        'protocol': PROTOCOL, 'entry': 'main', 'local_size': [LANES, 1, 1],
        'groups_x': groups, 'guest_sha256': guest_hash,
        'oracle_description': 'Each lane increments its own record fields, including repeated and page-crossing addresses. Verify all bytes, guards, directory and fault buffer.',
        'bindings': [
            {'set': 0, 'binding': 0, 'element': 0, 'type': 'storage', 'input': 'null.bin', 'expected': 'null.bin'},
            {'set': 0, 'binding': 0, 'element': 1, 'type': 'storage', 'input': 'pages.bin', 'expected': 'expected.bin'},
            {'set': 0, 'binding': 1, 'type': 'uniform', 'input': 'user.bin', 'expected': 'user.bin'},
            {'set': 1, 'binding': 253, 'type': 'storage', 'input': 'faults.bin', 'expected': 'faults.bin'},
            {'set': 1, 'binding': 254, 'type': 'storage', 'input': 'directory.bin', 'expected': 'directory.bin'},
        ],
    }
    atomic_json(out / 'manifest.json', manifest)
    return out / 'manifest.json'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('guest', type=Path)
    parser.add_argument('out', type=Path)
    parser.add_argument('--fixture', choices=FIXTURES, required=True)
    parser.add_argument('--groups', type=int, default=8)
    args = parser.parse_args()
    print(write_fixture(args.guest, args.out, args.fixture, args.groups))
