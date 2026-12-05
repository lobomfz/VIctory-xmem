#!/usr/bin/env python3
"""Independent output oracle for the production-translated portable-root_uav fixture."""

import argparse
import hashlib
import json
from pathlib import Path
import struct

from bench import PROTOCOL

GUEST_SHA256 = 'ba40ce8c00fc30e81b9623815273540db23ca19b29be18e7008510d510020ce8'


def write_fixture(guest, out):
	if hashlib.sha256(Path(guest).read_bytes()).hexdigest() != GUEST_SHA256:
		raise ValueError('guest shader does not match the reviewed root UAV fixture')
	out = Path(out)
	out.mkdir(parents=True, exist_ok=False)
	# Root UAV begins four words inside the bound buffer. Keep canaries around it.
	canary = 0xA6A7A8A9
	(out / 'uav-in.bin').write_bytes(struct.pack('<40I', *([canary] * 40)))
	(out / 'uav-expected.bin').write_bytes(struct.pack('<40I', *([canary] * 4 + list(range(1, 33)) + [canary] * 4)))
	# The production translator packs USER_VIEW_BIAS into c0.z of its user data.
	(out / 'user.bin').write_bytes(struct.pack('<4I', 0, 0, 16, 0))
	manifest = {
		'protocol': PROTOCOL, 'local_size': [32, 1, 1], 'groups_x': 1,
		'guest_sha256': GUEST_SHA256,
		'oracle_description': 'Guest lane i writes i + 1 at byte 16 + 4*i. Compare all words and canaries.',
		'bindings': [
			{'set': 0, 'binding': 0, 'type': 'uniform', 'input': 'user.bin', 'expected': 'user.bin'},
			{'set': 1, 'binding': 0, 'type': 'storage', 'input': 'uav-in.bin', 'expected': 'uav-expected.bin'},
		],
	}
	path = out / 'manifest.json'
	path.write_text(json.dumps(manifest, indent=2) + '\n', encoding='utf-8')
	return path


if __name__ == '__main__':
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument('guest', type=Path)
	parser.add_argument('out', type=Path)
	args = parser.parse_args()
	print(write_fixture(args.guest, args.out))
