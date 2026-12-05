"""Broad structural SPIR-V inventory for compiler-only evidence.
The existing execution runner remains the authority on allowed interfaces.
"""
import struct
import hashlib
from pathlib import Path
from collections import Counter

STAGES = {0:'vert', 1:'tesc', 2:'tese', 3:'geom', 4:'frag', 5:'comp',
	5267:'task_nv', 5268:'mesh_nv', 5313:'rgen', 5314:'rint', 5315:'rahit',
	5316:'rchit', 5317:'rmiss', 5318:'rcall', 5364:'task', 5365:'mesh'}


def literal(words):
	raw = struct.pack(f'<{len(words)}I', *words)
	if b'\0' not in raw:
		raise ValueError('unterminated SPIR-V string')
	return raw.split(b'\0', 1)[0].decode('utf-8')


def inspect(path):
	path = Path(path)
	if not 20 <= path.stat().st_size <= 64 * 1024 * 1024:
		raise ValueError('SPIR-V size outside bounds')
	data = path.read_bytes()
	if len(data) % 4:
		raise ValueError('invalid SPIR-V alignment')
	words = struct.unpack(f'<{len(data)//4}I', data)
	if words[0] != 0x07230203 or words[1] not in range(0x10000,0x10601,0x100) or not words[3] or words[4]:
		raise ValueError('invalid SPIR-V header')
	entries, caps, extensions, counts = [], set(), set(), Counter()
	sets, bindings, access_bases, loads = {}, {}, {}, Counter()
	at = 5
	while at < len(words):
		n, op = words[at] >> 16, words[at] & 0xffff
		if not n or n > len(words) - at:
			raise ValueError('invalid SPIR-V instruction length')
		a = words[at+1:at+n]
		counts[op] += 1
		if op == 17:
			if len(a) != 1: raise ValueError('invalid capability')
			caps.add(a[0])
		elif op == 10:
			extensions.add(literal(a))
		elif op == 15:
			if len(a) < 3 or not 0 < a[1] < words[3]: raise ValueError('invalid entry point')
			entries.append({'stage':STAGES.get(a[0], f'unknown_{a[0]}'), 'name':literal(a[2:])})
		elif op == 71 and len(a) == 3:
			if a[1] == 34: sets[a[0]] = a[2]  # DescriptorSet
			if a[1] == 33: bindings[a[0]] = a[2]  # Binding
		elif op in (65, 66) and len(a) >= 3:  # OpAccessChain, OpInBoundsAccessChain
			access_bases[a[1]] = a[2]
		elif op == 61 and len(a) >= 3:  # OpLoad
			loads[a[2]] += 1
		at += n
	if not entries or any(not e['name'] for e in entries):
		raise ValueError('missing named entry point')
	# Static sites reached directly or through one access chain from a
	# decorated variable. This is not a general alias or execution analysis.
	direct_loads = Counter()
	for pointer, count in loads.items():
		base = access_bases.get(pointer, pointer)
		if base in sets and base in bindings:
			direct_loads[f'{sets[base]}:{bindings[base]}'] += count
	return {'sha256':hashlib.sha256(data).hexdigest(), 'bytes':len(data), 'version':hex(words[1]),
		'entries':entries, 'capabilities':sorted(caps), 'extensions':sorted(extensions),
		'direct_descriptor_loads':dict(sorted(direct_loads.items())),
		'opcode_counts':{str(k):v for k,v in sorted(counts.items())},
		'instruction_count':sum(counts.values()), 'target_env':'vulkan1.3' if words[1]>0x10500 else 'vulkan1.2' if words[1]>0x10300 else 'vulkan1.1'}
