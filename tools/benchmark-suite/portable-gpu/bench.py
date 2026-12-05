#!/usr/bin/env python3
"""Optional cross-platform Vulkan experiments; never converts CPU time into AMD FPS."""
import argparse
from contextlib import contextmanager
import copy
import hashlib
import json
import math
import os
import platform
import signal
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import control_fixture
import verdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROTOCOL = 1
CHECKPOINT_VERSION = 5
HARDWARE_TYPES = (1, 2)
MAX_BUFFER_BYTES = 64 * 1024 * 1024
MAX_ARTIFACT_BYTES = 512 * 1024 * 1024
T95 = [None, 12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160, 2.145, 2.131]


def digest(path):
	h = hashlib.sha256()
	with Path(path).open("rb") as f:
		for chunk in iter(lambda: f.read(1024 * 1024), b""):
			h.update(chunk)
	return h.hexdigest()


def atomic_json(path, data):
	path = Path(path)
	path.parent.mkdir(parents=True, exist_ok=True)
	name = None
	try:
		with tempfile.NamedTemporaryFile(mode='w', encoding='utf-8', dir=path.parent, delete=False) as f:
			name = f.name
			json.dump(data, f, indent=2, allow_nan=False, sort_keys=True)
			f.write('\n')
			f.flush()
			os.fsync(f.fileno())
		os.replace(name, path)
	finally:
		if name and os.path.exists(name):
			os.unlink(name)


def execute(args, timeout=60, cwd=None):
	# a converter can spawn compiler children; bound the process tree, not only its parent
	options = {'creationflags': subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == 'nt' else {'start_new_session': True}
	p = subprocess.Popen([str(x) for x in args], cwd=cwd, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)
	try:
		stdout, stderr = p.communicate(timeout=timeout)
	except (subprocess.TimeoutExpired, KeyboardInterrupt):
		if os.name == 'nt':
			try:
				subprocess.run(['taskkill', '/PID', str(p.pid), '/T', '/F'], timeout=5, capture_output=True, check=False)
			except (OSError, subprocess.TimeoutExpired):
				pass
			if p.poll() is None: p.kill()
		else:
			try: os.killpg(p.pid, signal.SIGKILL)
			except ProcessLookupError: pass
		# avoid waiting indefinitely for a detached process with inherited pipes
		p.stdout.close(); p.stderr.close()
		p.wait(timeout=5)
		raise
	if p.returncode:
		raise RuntimeError(f'{Path(str(args[0])).name} exited {p.returncode}: {stderr[-3000:]}')
	return stdout


def find_tool(name):
	candidate = shutil.which(name)
	if not candidate and os.environ.get('VULKAN_SDK'):
		root = Path(os.environ['VULKAN_SDK'])
		for directory in ('bin', 'Bin'):
			for suffix in ('', '.exe'):
				p = root / directory / (name + suffix)
				if p.is_file():
					return str(p)
	if not candidate:
		raise RuntimeError(f'{name} not found; install Vulkan SDK or put tool on PATH')
	return candidate


def find_runner(value=None):
	if value:
		return str(Path(value).resolve(strict=True))
	for directory in (HERE / 'build', HERE / 'build' / 'Release'):
		for name in ('victory-vk-bench', 'victory-vk-bench.exe'):
			p = directory / name
			if p.is_file():
				return str(p)
	raise RuntimeError('runner missing; build it with CMake (see README)')


def remaining(deadline, limit=60):
	left = deadline - time.monotonic()
	if left <= 0:
		raise TimeoutError('overall time budget exhausted')
	return min(left, limit)


def devices(runner, deadline=float('inf')):
	return json.loads(execute([runner, 'probe'], timeout=remaining(deadline,20)))['devices']


def choose_device(items, mode, index=None, min_api=0x401000):
	valid = [d for d in items if d['queue_family'] >= 0 and d.get('api_version',0x401000)>=min_api]
	if index is not None:
		valid = [d for d in valid if d['index'] == index]
	if mode == 'hardware':
		valid = [d for d in valid if d['device_type'] in HARDWARE_TYPES and not d['software']]
	elif mode == 'software':
		valid = [d for d in valid if d['software']]
	else:
		# unknown and virtual devices require explicit selection
		valid = [d for d in valid if d['device_type'] in (*HARDWARE_TYPES, 4) or index is not None]
	if not valid:
		raise RuntimeError(f'no compatible Vulkan compute device for mode {mode}')
	return sorted(valid, key=lambda d: (not d['software'], d['timestamp_bits'] > 0, d['device_type'] == 2), reverse=True)[0]


def binding_key(binding, set_index=0):
	return f'{set_index}-{binding}' if set_index else str(binding)


def manifest_binding_key(binding):
	return binding_key(binding['binding'], binding.get('set', 0)) + (f"_e{binding['element']}" if 'element' in binding else '')


def manifest_layout(items):
	kinds, shapes = {}, {}
	for b in items:
		key = binding_key(b['binding'], b.get('set',0))
		if key in kinds and kinds[key]!=b['type']:
			raise ValueError('mixed descriptor types within a binding')
		kinds[key]=b['type']
		element=b.get('element')
		if key in shapes and (element is None or None in shapes[key]):
			raise ValueError('mixed or duplicate scalar/array descriptor binding')
		if element in shapes.setdefault(key,set()):raise ValueError('duplicate descriptor element')
		shapes[key].add(element)
	arrays={}
	for key,indices in shapes.items():
		if indices=={None}: continue
		if any(type(i) is not int or not 0<=i<8 for i in indices) or indices!=set(range(len(indices))):
			raise ValueError('descriptor array must be fully populated from element zero')
		arrays[key]=len(indices)
	return kinds,arrays


def inspect_spirv(path):
	"""Conservative buffer-only interface check; not a replacement for spirv-val."""
	if Path(path).stat().st_size>MAX_BUFFER_BYTES:
		raise ValueError('SPIR-V file too large')
	data = Path(path).read_bytes()
	if len(data) < 20 or len(data) % 4:
		raise ValueError('invalid SPIR-V size')
	words = struct.unpack(f'<{len(data)//4}I', data)
	if words[0] != 0x07230203:
		raise ValueError('invalid SPIR-V magic')
	if words[1] not in range(0x00010000,0x00010601,0x100):
		raise ValueError('runner accepts SPIR-V up to 1.6')
	target_env = 'vulkan1.3' if words[1]>0x00010500 else 'vulkan1.2' if words[1]>0x00010300 else 'vulkan1.1'
	capabilities, entries, sizes, variables, pointers, decorations = [], [], {}, {}, {}, {}
	counts = {}
	arrays, constants = {}, {}
	i = 5
	while i < len(words):
		wc, op = words[i] >> 16, words[i] & 0xffff
		if wc == 0 or i + wc > len(words):
			raise ValueError('invalid SPIR-V instruction length')
		a = words[i+1:i+wc]
		counts[op] = counts.get(op, 0) + 1
		# reject truncated operands before indexing
		minimum = {17:1,15:3,16:2,71:2,32:3,59:3,28:3,29:2,43:3}.get(op,0)
		if len(a)<minimum:
			raise ValueError(f'truncated SPIR-V opcode {op}')
		if op == 17:
			capabilities.append(a[0])
		elif op == 15:
			name = struct.pack(f'<{len(a)-2}I', *a[2:]).split(b'\0', 1)[0].decode('utf-8')
			entries.append((a[0], a[1], name))
		elif op == 16 and len(a) >= 5 and a[1] == 17:
			sizes[a[0]] = list(a[2:5])
		elif op in (73,74,75):
			raise ValueError('grouped SPIR-V decorations unsupported')
		elif op == 71:
			tags = decorations.setdefault(a[0], {})
			if a[1] in (33,34) and a[1] in tags:
				raise ValueError('duplicate binding decoration')
			tags[a[1]] = a[2:]
		elif op == 28:
			arrays[a[0]]=(a[1],a[2])
		elif op == 29:
			arrays[a[0]]=(a[1],None)
		elif op == 43 and len(a)==3:
			constants[a[1]]=a[2]
		elif op == 32:
			pointers[a[0]] = (a[1], a[2])
		elif op == 59:
			variables[a[1]] = (a[0], a[2])
		i += wc
	if len(entries) != 1 or entries[0][0] != 5 or entries[0][1] not in sizes:
		raise ValueError('one compute entry with fixed LocalSize is required')
	subgroup_ops = {61:1, 62:2, 63:4, 64:8, 65:16, 66:32}
	required_subgroup_ops = 0
	for cap in capabilities:
		required_subgroup_ops |= subgroup_ops.get(cap, 0)
	descriptor_ops={28:1,30:2,5301:0,5302:4,5306:8,5308:16}
	required_descriptor_ops=0
	for cap in capabilities:
		required_descriptor_ops |= descriptor_ops.get(cap,0)
	unsupported = set(capabilities) - {0, 1, 5345, *subgroup_ops, *descriptor_ops}
	if unsupported:
		raise ValueError(f'advanced SPIR-V capabilities unsupported: {sorted(unsupported)}')
	bindings = {}
	descriptor_arrays={}
	descriptor_aliases={}
	for var, (pointer, storage) in variables.items():
		if storage not in (0, 2, 9, 12):
			continue
		if storage in (0, 9):
			raise ValueError('images/samplers or push constants are unsupported')
		d = decorations.get(var, {})
		if d.get(34) not in ((0,), (1,)) or 33 not in d or len(d[33]) != 1:
			raise ValueError('only explicit set 0 or 1 buffer bindings are supported')
		pointee = pointers[pointer][1]
		array_length = None
		is_array = pointee in arrays
		if is_array:
			pointee,length_id=arrays[pointee]
			if length_id is not None:
				array_length=constants.get(length_id)
				if type(array_length) is not int or not 1<=array_length<=8:
					raise ValueError('fixed descriptor array length is not supported')
			elif not required_descriptor_ops & 4:
				raise ValueError('runtime descriptor array capability missing')
		tags = decorations.get(pointee, {})
		if storage == 12 and 2 in tags or storage == 2 and 3 in tags:
			kind = 'storage'
		elif storage == 2 and 2 in tags:
			kind = 'uniform'
		else:
			raise ValueError('descriptor arrays or non-buffer resources unsupported')
		binding = binding_key(d[33][0], d[34][0])
		if binding in bindings:
			# Vulkan permits storage-buffer aliases with compatible descriptor
			# shapes (for example typed views of the same raw directory).
			# The external validator and exact manifest remain mandatory.
			if (kind != 'storage' or bindings[binding] != kind
					or is_array != (binding in descriptor_arrays)
					or (is_array and descriptor_arrays[binding] != array_length)):
				raise ValueError(f'incompatible duplicate shader binding {binding}: '
					f'{bindings[binding]}/{descriptor_arrays.get(binding, "scalar")} vs '
					f'{kind}/{array_length if is_array else "scalar"}')
			descriptor_aliases[binding]=descriptor_aliases.get(binding,1)+1
			continue
		bindings[binding] = kind
		if is_array: descriptor_arrays[binding]=array_length
	return {'entry': entries[0][2], 'local_size': sizes[entries[0][1]], 'bindings': bindings, 'target_env': target_env,
		'requires_vulkan_memory_model': 5345 in capabilities, 'descriptor_arrays':descriptor_arrays, 'descriptor_aliases':descriptor_aliases, 'required_descriptor_ops':required_descriptor_ops, 'required_subgroup_ops': required_subgroup_ops, 'bytes': len(data), 'instructions_total': sum(counts.values()), 'opcode_counts': {str(k): v for k,v in sorted(counts.items())}, 'sha256': digest(path)}


def validate_manifest(path):
	path = Path(path).resolve()
	m = json.loads(path.read_text(encoding='utf-8'))
	if m.get('protocol') != PROTOCOL:
		raise ValueError('unsupported manifest protocol')
	local = m.get('local_size')
	if not isinstance(local,list) or len(local)!=3 or any(type(x) is not int or not 1<=x<=1024 for x in local) or math.prod(local)>1024:
		raise ValueError('invalid fixed local size')
	if not isinstance(m.get('entry','main'),str) or not m.get('entry','main') or '\0' in m.get('entry','main'):
		raise ValueError('invalid entry point')
	groups = m['groups_x']
	if type(groups) is not int or not 1 <= groups <= 65535:
		raise ValueError('invalid dispatch group count')
	if not isinstance(m.get('bindings'), list) or not 1 <= len(m['bindings']) <= 8:
		raise ValueError('one to eight buffer bindings required')
	seen = set()
	files = {}
	total_bytes = 0
	for b in m['bindings']:
		index, set_index = b['binding'], b.get('set', 0)
		if type(index) is not int or not 0 <= index <= 1024 or type(set_index) is not int or set_index not in (0, 1):
			raise ValueError('invalid buffer set or binding')
		if 'element' in b and (type(b['element']) is not int or not 0<=b['element']<8):
			raise ValueError('invalid descriptor array element')
		binding = manifest_binding_key(b)
		if binding in seen or b['type'] not in ('storage','uniform'):
			raise ValueError('invalid or duplicate buffer binding')
		seen.add(binding)
		for key in ('input', 'expected'):
			p = (path.parent / b[key]).resolve(strict=True)
			b[key] = str(p)
			if not 0<p.stat().st_size<=MAX_BUFFER_BYTES:
				raise ValueError('buffer file size outside supported range')
			files[f'{binding}/{key}'] = digest(p)
		n = Path(b['input']).stat().st_size
		total_bytes += n
		if total_bytes > MAX_BUFFER_BYTES:
			raise ValueError('combined input buffer size exceeds 64 MiB')
		if not 0 < n <= 64 * 1024 * 1024 or n % 4 or n != Path(b['expected']).stat().st_size:
			raise ValueError('invalid buffer size or oracle length')
		if b['type'] == 'uniform' and files[f'{binding}/input'] != files[f'{binding}/expected']:
			raise ValueError('uniform buffer must remain unchanged')
	manifest_layout(m['bindings'])
	if all(files[f'{key}/input'] == files[f'{key}/expected'] for key in seen):
		raise ValueError('all outputs equal initial contents; no positive write oracle')
	return m, files


def prepare_shader(path, manifest, validator, deadline=float('inf')):
	p = Path(path).resolve(strict=True)
	info = inspect_spirv(p)
	if info['entry'] != manifest.get('entry','main') or info['local_size'] != manifest['local_size']:
		raise ValueError('shader entry point or local size mismatch')
	bindings,arrays=manifest_layout(manifest['bindings'])
	declared=info.get('descriptor_arrays',{})
	if set(arrays)!=set(declared) or any(declared[k] is not None and declared[k]!=v for k,v in arrays.items()):
		raise ValueError('shader descriptor array shape differs from fully populated manifest')
	if info['bindings'] != bindings:
		raise ValueError(f'shader bindings {info["bindings"]} != manifest {bindings}')
	known_control = p.read_bytes() in (control_fixture.affine_spirv(), control_fixture.affine_spirv(control_fixture.INCREMENT+1), control_fixture.affine_spirv(extra_rounds=control_fixture.SLOW_ROUNDS))
	if known_control and (len(manifest['bindings'])!=1 or manifest['groups_x']*64*4 != Path(manifest['bindings'][0]['input']).stat().st_size):
		raise ValueError('control buffer length does not match dispatch')
	if validator is None:
		if not known_control: raise ValueError('external spirv-val required for non-control shaders')
	else:
		execute([validator, '--target-env', info['target_env'], p], timeout=remaining(deadline,20))
	if digest(p)!=info['sha256']: raise ValueError('shader changed during validation')
	return p, info


def block_order(index):
	return (0,1,1,0) if index%2==0 else (1,0,0,1)


def arm_indices(index, side, balanced):
	return tuple(i for i,v in enumerate(block_order(index) if balanced else (0,1,1,0)) if v==side)


def paired_summary(blocks, key, threshold=2.0, balanced=False, resolution_ms=0):
	# statistical unit is the complete ABBA block, not an individual dispatch
	r = []
	for index,block in enumerate(blocks):
		values = [statistics.median(s[key]) if s[key] else 0 for s in block]
		if len(values) != 4 or any(not math.isfinite(x) or x <= 0 for x in values):
			return {'classification':'unavailable', 'reason':'missing or zero-resolution timing'}
		logs=list(map(math.log,values))
		r.append((sum(logs[i] for i in arm_indices(index,1,balanced))-sum(logs[i] for i in arm_indices(index,0,balanced)))/2)
	if not r:
		return {'classification':'unavailable'}
	mean = statistics.mean(r)
	pct = lambda x: 100 * math.expm1(x)
	result = {'paired_change_pct':pct(mean), 'blocks':len(r), 'classification':'descriptive', 'ci95_pct':None,'practical_threshold_pct':threshold,
		'baseline_median_ms':statistics.median(statistics.median(block[i][key]) for index,block in enumerate(blocks) for i in arm_indices(index,0,balanced)),
		'candidate_median_ms':statistics.median(statistics.median(block[i][key]) for index,block in enumerate(blocks) for i in arm_indices(index,1,balanced))}
	if len(r) < 4:
		return result
	if balanced and len(r)%2:
		result['classification']='inconclusive_unbalanced'
		return result
	se = statistics.stdev(r) / math.sqrt(len(r))
	critical = T95[min(len(r)-1, len(T95)-1)]
	# widen the interval conservatively for timestamp quantization (one tick at each endpoint)
	uncertainty=0.0
	if resolution_ms>0:
		minimum=min(statistics.median(arm[key]) for block in blocks for arm in block)
		if minimum<=2*resolution_ms:
			result['classification']='inconclusive_resolution';return result
		uncertainty=2*max(-math.log1p(-resolution_ms/minimum),math.log1p(resolution_ms/minimum))
	lo, hi = pct(mean-critical*se-uncertainty), pct(mean+critical*se+uncertainty)
	result['timestamp_quantization_log_margin']=uncertainty
	result['ci95_pct'] = [lo,hi]
	result['classification'] = 'improved' if hi < -threshold else 'regressed' if lo > threshold else 'equivalent_within_threshold' if lo >= -threshold and hi <= threshold else 'inconclusive'
	def drift(side):
		return [100*(statistics.median(block[j][key])/statistics.median(block[i][key])-1) for index,block in enumerate(blocks) for i,j in [arm_indices(index,side,balanced)]]
	result['median_abs_baseline_drift_pct']=statistics.median(map(abs,drift(0)))
	result['median_abs_candidate_drift_pct']=statistics.median(map(abs,drift(1)))
	result['max_abs_arm_drift_pct']=max(map(abs,drift(0)+drift(1)))
	if max(result['median_abs_baseline_drift_pct'],result['median_abs_candidate_drift_pct'])>5 or result['max_abs_arm_drift_pct']>15:
		result['classification']='inconclusive_drift'
	return result


def timestamp_quality(blocks, device):
	# submit-to-fence time is a conservative upper-bound on one timestamp interval
	bits = device.get('timestamp_bits', 0)
	period = device.get('timestamp_period_ns', 0)
	if type(bits) is not int or not 1 <= bits <= 64 or not isinstance(period, (int,float)) or not math.isfinite(period) or period <= 0:
		return 'unavailable'
	wrap_ms = (2 ** bits) * period / 1e6
	for block in blocks:
		for arm in block:
			if any(w >= wrap_ms for w in arm['submit_wall_ms']):
				return 'inconclusive_timestamp_wrap'
			# allow some uncertainty at the clock boundary; reject grossly inconsistent timings
			if any(t > w + max(0.1, 0.1*w) for t,w in zip(arm['timestamp_ms'], arm['submit_wall_ms'])):
				return 'inconclusive_timestamp_clock'
	return None


def verify_expected_inputs(args, manifest_sha, files, base_sha, cand_sha):
	# production_pair freezes the oracle and converted code before invoking compare
	pinned = getattr(args, 'expected_inputs', None)
	actual = {'manifest_sha256':manifest_sha,'data_sha256':files,'base_sha256':base_sha,'candidate_sha256':cand_sha}
	if pinned is not None and actual != pinned:
		raise ValueError('production comparison input changed after conversion')


def validate_runner_metrics(r, manifest):
	if r.get('runner_protocol')!=3 or r.get('memory_class')!='host_visible':
		raise ValueError('incompatible Vulkan runner; rebuild v3')
	flags=r.get('buffer_memory_flags')
	if not isinstance(flags,list) or len(flags)!=len(manifest['bindings']) or any(type(v) is not int or v<0 or not v&2 for v in flags):
		raise ValueError('invalid runner memory placement evidence')
	if r.get('dispatch_groups_x')!=manifest['groups_x']:
		raise ValueError('runner dispatch shape differs from fixture')
	if type(r.get('allocated_buffer_bytes')) is not int or r['allocated_buffer_bytes']<=0:
		raise ValueError('invalid allocated buffer bytes')
	for k in ('init_ms','compile_ms'):
		if type(r.get(k)) not in (int,float) or not math.isfinite(r[k]) or r[k]<0:
			raise ValueError('invalid runner resource metrics')


def run_arm(runner, shader, manifest, device, args, folder, deadline):
	folder.mkdir(parents=True, exist_ok=False)
	cmd = [runner,'run',shader,manifest.get('entry','main'),manifest['groups_x'],args.samples,args.warmup,device['index'],folder]
	for b in manifest['bindings']:
		if 'input_sha256' in b and digest(b['input']) != b['input_sha256']:
			raise ValueError('staged buffer input changed')
		cmd.extend([manifest_binding_key(b),b['type'],b['input']])
	left = deadline - time.monotonic()
	if left <= 0:
		raise TimeoutError('overall time budget exhausted')
	r = json.loads(execute(cmd, timeout=min(left,args.arm_timeout)))
	for b in manifest['bindings']:
		if 'input_sha256' in b and digest(b['input'])!=b['input_sha256']:
			raise ValueError('staged buffer input changed during execution')
	if r['device_info'] != device:
		raise RuntimeError('device/driver/timestamp period changed during comparison')
	if not all(isinstance(r.get(k),list) for k in ('timestamp_ms','submit_wall_ms')) or len(r['submit_wall_ms']) != args.samples or len(r['timestamp_ms']) != (args.samples if device['timestamp_bits'] else 0):
		raise RuntimeError('missing timing samples')
	if any(type(x) not in (int,float) or not math.isfinite(x) or x < 0 for key in ('timestamp_ms','submit_wall_ms') for x in r[key]):
		raise RuntimeError('invalid timing samples')
	for b in manifest['bindings']:
		key = manifest_binding_key(b)
		p = folder / f'{key}.bin'
		if digest(p) != (b['expected_sha256'] if 'expected_sha256' in b else digest(b['expected'])):
			raise ValueError(f'correctness failure: binding {key} differs from independent oracle')
	r['output_sha256'] = {key:digest(folder / f'{key}.bin') for key in map(manifest_binding_key, manifest['bindings'])}
	r['correctness'] = 'exact_bytes'
	r['shader_sha256']=digest(shader)
	validate_runner_metrics(r,manifest)
	atomic_json(folder/'result.json',r)
	return r


def snapshot_file(source, destination, expected_sha=None):
	# copy once; verify the captured bytes rather than mutable source paths
	if not 0<Path(source).stat().st_size<=MAX_BUFFER_BYTES:
		raise ValueError('input size outside supported range')
	shutil.copyfile(source,destination)
	actual=digest(destination)
	if expected_sha is not None and actual != expected_sha:
		raise ValueError(f'input changed while staging: {source}')
	return actual


def stage_inputs(args, directory, manifest, hashes):
	base=directory/'base.spv'; candidate=directory/'candidate.spv'
	snapshot_file(args.base,base);snapshot_file(args.candidate,candidate)
	for b in manifest['bindings']:
		binding = manifest_binding_key(b)
		for key in ('input','expected'):
			path=directory/f'{binding}-{key}.bin'
			snapshot_file(b[key],path,hashes[f'{binding}/{key}'])
			b[key]=str(path)
		b['expected_sha256']=hashes[f'{binding}/expected']
		b['input_sha256']=hashes[f'{binding}/input']
	return base,candidate


def validate_checkpoint(checkpoint, identity, manifest, device, args, output_root=None):
	if checkpoint.get('version') != CHECKPOINT_VERSION or checkpoint.get('identity') != identity:
		raise RuntimeError('checkpoint identity/version mismatch; start a new comparison')
	age=time.time()-checkpoint['created_unix']
	if not 0 <= age <= 3600:
		raise RuntimeError('checkpoint clock mismatch or older than one hour; rerun')
	blocks=checkpoint['blocks']
	if not isinstance(blocks,list) or len(blocks)>args.blocks:
		raise ValueError('invalid checkpoint block count')
	expected={manifest_binding_key(b):b['expected_sha256'] for b in manifest['bindings']}
	seen_artifacts=set()
	for block_index,block in enumerate(blocks):
		if not isinstance(block,list) or len(block)!=4:
			raise ValueError('invalid checkpoint: incomplete ABBA block')
		for index,arm in enumerate(block):
			shader=identity['base' if block_order(block_index)[index]==0 else 'candidate']['sha256']
			if arm.get('shader_sha256')!=shader:
				raise ValueError('invalid checkpoint shader/arm identity')
			if arm.get('device_info')!=device or arm.get('correctness')!='exact_bytes' or arm.get('output_sha256')!=expected:
				raise ValueError('invalid checkpoint: device or correctness evidence mismatch')
			if any(type(arm.get(k)) not in (int,float) or not math.isfinite(arm[k]) or arm[k]<0 for k in ('allocated_buffer_bytes','compile_ms')):
				raise ValueError('invalid checkpoint resource metrics')
			if output_root is not None:
				validate_runner_metrics(arm,manifest)
				root=Path(output_root).resolve()
				dirpath=(root/arm['artifact_dir']).resolve(strict=True)
				if not dirpath.is_relative_to(root) or dirpath==root:
					raise ValueError('checkpoint artifact outside output directory')
				if dirpath in seen_artifacts or dirpath.name!=str(index) or not dirpath.parent.name.startswith(f'block-{block_index:02d}-'):
					raise ValueError('checkpoint duplicate or incorrect block artifact')
				seen_artifacts.add(dirpath)
				if json.loads((dirpath/'result.json').read_text())!=arm:
					raise ValueError('checkpoint arm artifact differs')
				for binding,expected_sha in expected.items():
					if digest(dirpath/f'{binding}.bin')!=expected_sha:
						raise ValueError('checkpoint output artifact differs')
			for key,n in [('timestamp_ms',args.samples if device['timestamp_bits'] else 0),('submit_wall_ms',args.samples)]:
				values=arm.get(key)
				if not isinstance(values,list) or len(values)!=n or any(type(x) not in (int,float) or not math.isfinite(x) or x<0 for x in values):
					raise ValueError('invalid checkpoint timing samples')
	return blocks


@contextmanager
def renderer_lock(path=None, *, scope='renderer'):
	# prevent two copies of our harness on one host from benchmarking simultaneously
	# OS locks release automatically even when the owner is terminated
	if path is None:
		uid=str(os.getuid()) if hasattr(os,'getuid') else hashlib.sha256(os.environ.get('USERNAME','default').encode()).hexdigest()[:16]
		if scope not in ('renderer','orchestration'):
			raise ValueError('unknown benchmark lock scope')
		name='victory-vulkan-bench' if scope=='renderer' else 'victory-pr-bench'
		path=Path(tempfile.gettempdir())/f'{name}-{uid}.lock'
	with Path(path).open('a+b') as f:
		if f.tell()==0:f.write(b'0');f.flush()
		f.seek(0)
		try:
			if os.name=='nt':
				import msvcrt
				msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)
			else:
				import fcntl
				fcntl.flock(f.fileno(),fcntl.LOCK_EX|fcntl.LOCK_NB)
		except OSError as e:
			raise RuntimeError('another portable Vulkan benchmark is running on this host') from e
		try:yield
		finally:
			f.seek(0)
			if os.name=='nt':msvcrt.locking(f.fileno(),msvcrt.LK_UNLCK,1)
			else:fcntl.flock(f.fileno(),fcntl.LOCK_UN)


def compare(args):
	deadline=getattr(args,'deadline',time.monotonic()+args.budget)
	out=Path(args.out).resolve()
	out.mkdir(parents=True,exist_ok=True)
	# never overwrite an old result accidentally; a resume replaces final reports only
	if not args.resume and any(out.iterdir()):
		raise RuntimeError('output directory is not empty; use --resume or new --out')
	lock=out/'.running'
	try:
		fd=os.open(lock,os.O_CREAT|os.O_EXCL|os.O_WRONLY,0o600)
	except FileExistsError:
		raise RuntimeError('output locked; remove .running only after verifying no process is active')
	try:
		os.close(fd)
		# do not leave a stale success summary visible when preflight fails
		atomic_json(out/'attempt.json',{'status':'running'})
		for old in ('results.json','summary.md','report.html','ai-summary.json'):
			(out/old).unlink(missing_ok=True)
		try:
			with renderer_lock(), tempfile.TemporaryDirectory(prefix='victory-vk-inputs-') as tmp:
				compare_locked(args,out,Path(tmp),deadline)
			atomic_json(out/'attempt.json',{'status':'complete'})
		except (Exception, KeyboardInterrupt) as e:
			atomic_json(out/'attempt.json',{'status':'incomplete_or_failed','reason':str(e)})
			for old in ('results.json','summary.md','report.html'):
				(out/old).unlink(missing_ok=True)
			atomic_json(out/'ai-summary.json',{'status':'incomplete_or_failed','reason':str(e),'timing_verdict':None})
			raise
	finally:
		lock.unlink(missing_ok=True)


def compare_locked(args,out,staging,deadline):
	runner = find_runner(args.runner)
	manifest_sha=digest(args.manifest)
	manifest, files = validate_manifest(args.manifest)
	if digest(args.manifest)!=manifest_sha:
		raise ValueError('manifest changed during validation')
	base,cand=stage_inputs(args,staging,manifest,files)
	try: validator = find_tool('spirv-val')
	except RuntimeError:
		if not getattr(args,'builtin_control',False): raise
		validator=None
	base, bi = prepare_shader(base, manifest, validator,deadline)
	cand, ci = prepare_shader(cand, manifest, validator,deadline)
	min_api = max({'vulkan1.1':0x401000,'vulkan1.2':0x402000,'vulkan1.3':0x403000}[info['target_env']] for info in (bi,ci))
	required = bi.get('required_subgroup_ops',0) | ci.get('required_subgroup_ops',0)
	items = devices(runner,deadline)
	if bi.get('requires_vulkan_memory_model') or ci.get('requires_vulkan_memory_model'):
		min_api=max(min_api,0x402000)
		items=[d for d in items if d.get('vulkan_memory_model') is True]
		if not items:raise RuntimeError('required Vulkan memory model unavailable')
	if required:
		items = [d for d in items if d.get('subgroup_stages',0) & 32 and d.get('subgroup_operations',0) & required == required]
		if not items: raise RuntimeError('required compute subgroup capabilities unavailable')
	descriptor_required=bi.get('required_descriptor_ops',0)|ci.get('required_descriptor_ops',0)
	if descriptor_required:
		items=[d for d in items if d.get('descriptor_features',0)&descriptor_required==descriptor_required]
		if not items:raise RuntimeError('required descriptor indexing features unavailable')
	device = choose_device(items, args.mode, args.device, min_api)
	verify_expected_inputs(args,manifest_sha,files,bi['sha256'],ci['sha256'])
	requested={'blocks':args.blocks,'samples':args.samples,'warmup':args.warmup}
	# identical device code has no optimization-specific timing evidence; do not burn a Standard/Full budget
	if bi['sha256']==ci['sha256'] and not getattr(args,'measure_identical',False):
		args=copy.copy(args)
		args.blocks=1;args.samples=min(args.samples,5);args.warmup=min(args.warmup,2)
	if args.blocks*4*sum(Path(b['input']).stat().st_size for b in manifest['bindings']) > MAX_ARTIFACT_BYTES:
		raise ValueError('planned output artifacts exceed 512 MiB; use smaller fixtures or fewer blocks')
	limits=device.get('compute_limits')
	if limits and (any(x>y for x,y in zip(manifest['local_size'],limits['local_size'])) or math.prod(manifest['local_size'])>limits['invocations'] or manifest['groups_x']>limits['groups_x']):
		raise ValueError('fixture exceeds device compute limits')
	identity = {'protocol':PROTOCOL,'runner_sha256':digest(runner),'orchestrator_sha256':digest(__file__),'reporter_sha256':digest(verdict.__file__),'controls_sha256':digest(control_fixture.__file__),
		'base':bi,'candidate':ci,'base_revision':args.base_revision,'candidate_revision':args.candidate_revision,
		'fixture_sha256':manifest_sha,'data_sha256':files,'device':device,'host':platform.platform(),
		'machine':platform.machine(),'validator_version':execute([validator,'--version'],timeout=remaining(deadline,20)).strip() if validator else 'builtin_control_only_external_validator_unavailable','validator_sha256':digest(validator) if validator and Path(validator).is_file() else None,
		'icd_environment':{k:os.environ.get(k) for k in ('VK_DRIVER_FILES','VK_ICD_FILENAMES','VK_ADD_DRIVER_FILES','VK_LOADER_DRIVERS_SELECT','VK_LOADER_DRIVERS_DISABLE','VK_LAYER_PATH','VK_INSTANCE_LAYERS','VK_LOADER_LAYERS_ENABLE','VK_LOADER_LAYERS_DISABLE','DYLD_LIBRARY_PATH','LD_LIBRARY_PATH','MESA_SHADER_CACHE_DISABLE','LP_NUM_THREADS','MVK_CONFIG_USE_METAL_ARGUMENT_BUFFERS')},
		'samples':args.samples,'warmup':args.warmup,'profile':args.profile,'blocks':args.blocks,'requested':requested,'schedule':'alternating_ABBA_BAAB'}
	cp = out/'checkpoint.json'
	blocks = []
	if cp.exists():
		if not args.resume:
			raise RuntimeError('output already has checkpoints; use --resume or new --out')
		checkpoint = json.loads(cp.read_text())
		blocks = validate_checkpoint(checkpoint,identity,manifest,device,args,out)
		created = checkpoint['created_unix']
	else:
		created = time.time()
		atomic_json(cp,{'version':CHECKPOINT_VERSION,'identity':identity,'created_unix':created,'blocks':blocks})
		if args.resume:
			print('no completed blocks to resume',file=sys.stderr)
	try:
		for block_idx in range(len(blocks),args.blocks):
			block = []
			# interrupted partial blocks are never included in the estimate
			folder = Path(tempfile.mkdtemp(prefix=f'block-{block_idx:02d}-',dir=out))
			for arm, side in enumerate(block_order(block_idx)):
				shader=(base,cand)[side]
				info=(bi,ci)[side]
				if digest(shader)!=info['sha256']:
					raise ValueError('staged shader changed')
				arm_dir=folder/f'{arm}'
				result=run_arm(runner,shader,manifest,device,args,arm_dir,deadline)
				if result['shader_sha256']!=info['sha256'] or digest(runner)!=identity['runner_sha256']:
					raise ValueError('runner or shader changed during execution')
				result['artifact_dir']=arm_dir.relative_to(out).as_posix()
				atomic_json(arm_dir/'result.json',result)
				block.append(result)
			blocks.append(block)
			atomic_json(cp,{'version':CHECKPOINT_VERSION,'identity':identity,'created_unix':created,'blocks':blocks})
			print(f'completed paired block {len(blocks)}/{args.blocks}',file=sys.stderr)
	except (OSError, KeyError, RuntimeError, ValueError, TimeoutError, subprocess.TimeoutExpired) as e:
		for old in ('results.json','summary.md'):
			(out/old).unlink(missing_ok=True)
		atomic_json(out/'ai-summary.json',{'status':'incomplete_or_failed','reason':str(e),'completed_blocks':len(blocks),'timing_verdict':None})
		raise
	timestamps = paired_summary(blocks,'timestamp_ms',balanced=True,resolution_ms=device.get('timestamp_period_ns',0)/1e6)
	timestamps['measurement_scope']='device_queue_timestamp_interval'
	wall = paired_summary(blocks,'submit_wall_ms',balanced=True)
	wall['measurement_scope']='host_submit_and_fence_wait_only'
	kind = 'software_execution' if device['software'] else 'native_device_execution' if device['device_type'] in HARDWARE_TYPES else 'unknown_device_execution'
	# software, virtual and unknown device timings never get a hardware verdict
	if kind != 'native_device_execution':
		for stats in (timestamps,wall):
			stats['raw_statistical_classification']=stats['classification']
			stats['classification']='descriptive_renderer_only' if 'paired_change_pct' in stats else 'unavailable'
		# software timing describes this CPU renderer, not GPU speed
		recommendation = 'correctness_validated_for_fixture; hardware performance unverified'
	elif timestamps['classification'] == 'improved':
		recommendation = 'candidate_for_hardware_validation_on_target_gpu'
	else:
		recommendation = 'no proven device timing improvement; do not reject other architectures automatically'
	# flag quantization; single dispatches too near timestamp resolution are inconclusive
	if kind=='native_device_execution' and 'baseline_median_ms' in timestamps:
		floor_ms=20*device['timestamp_period_ns']/1e6
		if min(timestamps['baseline_median_ms'],timestamps['candidate_median_ms'])<floor_ms:
			timestamps['classification']='inconclusive_resolution'
			recommendation='increase workload size; dispatch timing near timestamp resolution'
	quality = timestamp_quality(blocks,device)
	placements=[tuple(arm.get('buffer_memory_flags') or []) for block in blocks for arm in block]
	if len(set(placements))>1:
		quality='inconclusive_memory_placement'
	if any(os.environ.get(k) for k in ('VK_INSTANCE_LAYERS','VK_LOADER_LAYERS_ENABLE')):
		quality='diagnostic_layers_enabled'
	if args.resume:
		quality='inconclusive_resumed_session'
		recommendation='resumed checkpoints are useful for diagnosis; run a fresh uninterrupted comparison for a performance verdict'
	if quality and kind!='native_device_execution':
		timestamps['raw_statistical_classification']=quality
	if quality and kind=='native_device_execution':
		timestamps['classification']=quality
		recommendation='timestamp evidence unavailable or inconsistent; use larger validated workloads or another backend'
	if kind=='native_device_execution' and timestamps['classification']=='regressed':
		recommendation='investigate device regression; confirm on target architecture before rejecting'
	identical = bi['sha256'] == ci['sha256']
	if identical:
		for stats in (timestamps,wall):
			stats['calibration_classification']=stats['classification']
			stats['classification']='identical_spirv_control'
		recommendation='identical SPIR-V; this is a noise control, not a GPU code improvement'
	mem={arm:[block[i]['allocated_buffer_bytes'] for index,block in enumerate(blocks) for i in arm_indices(index,side,True)] for arm,side in [('baseline',0),('candidate',1)]}
	metrics={'allocated_buffer_bytes':{arm: max(v) for arm,v in mem.items()},'memory_class':'host_visible','buffer_memory_flags':{arm:[block[i].get('buffer_memory_flags') for index,block in enumerate(blocks) for i in arm_indices(index,side,True)] for arm,side in [('baseline',0),('candidate',1)]},'pipeline_create_ms':{arm:statistics.median(block[i]['compile_ms'] for index,block in enumerate(blocks) for i in arm_indices(index,side,True)) for arm,side in [('baseline',0),('candidate',1)]}}
	report = {'metrics':metrics,'requested_profile_counts':requested,'executed_profile_counts':{'blocks':args.blocks,'samples':args.samples,'warmup':args.warmup},'identical_spirv':identical,'timestamp_quality':quality,'identity':identity,'evidence':kind,'validation':identity['validator_version'],'coverage':'explicit_buffer_fixture_only','correctness':'exact_bytes_against_manifest_oracle','timestamp_comparison':timestamps,'wall_comparison':wall,'recommendation':recommendation,
		'completed_blocks':len(blocks),'resumed_session':bool(args.resume),'blocks':blocks,'gameplay_fps':None,'schedule':['ABBA' if i%2==0 else 'BAAB' for i in range(len(blocks))]}
	status,headline=verdict.gpu_verdict(report)
	report['verdict']={'status':status,'headline':headline}
	atomic_json(out/'results.json',report)
	atomic_json(out/'ai-summary.json',{k:v for k,v in report.items() if k not in ('blocks','identity')} | {'status':'complete','device':device,'base_sha256':bi['sha256'],'candidate_sha256':ci['sha256'],'base_revision':args.base_revision,'candidate_revision':args.candidate_revision})
	(out/'summary.md').write_text(verdict.gpu_markdown(report),encoding='utf-8')
	(out/'report.html').write_text(verdict.gpu_html(report),encoding='utf-8')
	print(out/'summary.md')


def smoke(args):
	out = Path(args.out).resolve(); out.mkdir(parents=True,exist_ok=True)
	if not args.resume and any(out.iterdir()):
		raise RuntimeError('smoke output directory is not empty')
	# generate known controls without requiring a GLSL compiler
	if args.resume:
		with tempfile.TemporaryDirectory() as tmp:
			ref=Path(tmp);atomic_json(ref/'fixture.json',control_fixture.generate(ref,args.groups))
			_,files=validate_manifest(ref/'fixture.json')
			sha=digest(ref/'affine.spv')
			# validate through compare's locked preflight so failed resume cannot leave a stale success report
			args.expected_inputs={'manifest_sha256':digest(ref/'fixture.json'),'data_sha256':files,'base_sha256':sha,'candidate_sha256':sha}
	else:
		atomic_json(out/'fixture.json',control_fixture.generate(out,args.groups))
	args.manifest=str(out/'fixture.json'); args.base=str(out/'affine.spv'); args.candidate=args.base; args.out=str(out/'aa'); args.base_revision=None; args.candidate_revision=None
	args.measure_identical=True;args.builtin_control=True
	compare(args)


def selftest(args):
	# one real A/A + one deliberately wrong shader; no hardware speed verdict from controls
	out=Path(args.out).resolve();out.mkdir(parents=True,exist_ok=True)
	if args.resume or any(out.iterdir()): raise RuntimeError('selftest requires a fresh output directory')
	atomic_json(out/'fixture.json',control_fixture.generate(out,args.groups))
	positive=copy.copy(args)
	positive.manifest=out/'fixture.json';positive.base=out/'affine.spv';positive.candidate=positive.base
	positive.out=out/'aa';positive.base_revision=None;positive.candidate_revision=None;positive.measure_identical=True;positive.builtin_control=True
	negative=copy.copy(positive);negative.candidate=out/'wrong.spv';negative.out=out/'negative';negative.profile='quick';negative.blocks=1;negative.samples=1;negative.warmup=0
	result={'status':'running','positive':False,'negative_rejected':False,'evidence':'synthetic_backend_controls_only'}
	try:
		compare(positive)
		result['positive']=True
		try: compare(negative)
		except ValueError as e:
			if 'correctness failure: binding' not in str(e): raise
			result['negative_rejected']=True
		else: raise RuntimeError('negative control was not rejected')
		if getattr(args,'sensitivity',False):
			# deliberately heavier but output-equivalent shader; sensitivity is device-dependent
			result['sensitivity']={}
			for name,base,candidate,expected in [('added_work','affine.spv','slow.spv','regressed'),('removed_work','slow.spv','affine.spv','improved')]:
				control=copy.copy(positive);control.base=out/base;control.candidate=out/candidate;control.out=out/name;control.profile='standard';control.blocks=4;control.samples=15;control.warmup=4
				compare(control)
				data=json.loads((control.out/'results.json').read_text());stat=data['timestamp_comparison'];raw=stat.get('raw_statistical_classification',stat['classification'])
				result['sensitivity'][name]={'expected':expected,'observed':raw,'change_pct':stat.get('paired_change_pct'),'ci95_pct':stat.get('ci95_pct'),'detected':raw==expected and data['timestamp_quality'] is None,'evidence':data['evidence']}
		result['status']='complete'
	finally:
		if result['status']!='complete':result['status']='incomplete_or_failed'
		atomic_json(out/'selftest.json',result)
	print(out/'selftest.json')


def convert(args):
	if not math.isfinite(args.budget) or args.budget<=0:
		raise ValueError('positive finite conversion budget required')
	# explicit converter adapter because dxil-spirv CLI and descriptor mappings vary
	deadline=time.monotonic()+args.budget
	input_path=Path(args.dxil).resolve(strict=True); output_path=Path(args.out).resolve()
	if output_path.exists():
		raise RuntimeError('refusing to overwrite SPIR-V output')
	cmd=args.command
	if cmd and cmd[0]=='--': cmd=cmd[1:]
	if not cmd or '{input}' in cmd[0] or '{output}' in cmd[0] or not any('{input}' in x for x in cmd[1:]) or not any('{output}' in x for x in cmd[1:]):
		raise ValueError('converter argv must contain {input} and {output}')
	output_path.parent.mkdir(parents=True,exist_ok=True)
	if output_path.with_suffix('.provenance.json').exists():
		raise RuntimeError('refusing to overwrite conversion provenance')
	converter = Path(shutil.which(cmd[0]) or cmd[0]).resolve(strict=True)
	converter_sha = digest(converter)
	with tempfile.TemporaryDirectory(prefix='dxil-convert-',dir=output_path.parent) as tmp:
		staged=Path(tmp)/'input.dxil'; converted=Path(tmp)/'output.spv'
		source_sha=snapshot_file(input_path,staged)
		actual=[str(converter),*[x.replace('{input}',str(staged)).replace('{output}',str(converted)) for x in cmd[1:]]]
		execute(actual,remaining(deadline,args.budget))
		if digest(staged)!=source_sha or digest(converter)!=converter_sha:
			raise ValueError('converter or staged DXIL changed during conversion')
		validator=find_tool('spirv-val')
		inspection=inspect_spirv(converted)
		execute([validator,'--target-env',inspection['target_env'],converted],timeout=remaining(deadline,20))
		meta={'source_dxil_sha256':source_sha,'spirv_sha256':inspection['sha256'],'converter_argv_template':cmd,'converter_sha256':converter_sha,'inspection':inspection}
		# publish exclusively; do not overwrite existing output
		f=output_path.open('xb')
		try:
			with f: f.write(converted.read_bytes())
			if digest(output_path)!=inspection['sha256']:
				raise ValueError('converted SPIR-V changed after validation')
			atomic_json(output_path.with_suffix('.provenance.json'),meta)
		except Exception:
			output_path.unlink(missing_ok=True);raise


def common(p):
	p.add_argument('--runner'); p.add_argument('--mode',choices=['auto','hardware','software'],default='auto'); p.add_argument('--device',type=int)
	p.add_argument('--profile',choices=['quick','standard','full'],default='quick'); p.add_argument('--blocks',type=int)
	p.add_argument('--samples',type=int); p.add_argument('--warmup',type=int); p.add_argument('--budget',type=float,default=120)
	p.add_argument('--arm-timeout',type=float,default=30); p.add_argument('--resume',action='store_true'); p.add_argument('--measure-identical',action='store_true'); p.add_argument('--out',required=True)


def main():
	p=argparse.ArgumentParser(description=__doc__); sub=p.add_subparsers(dest='command_name',required=True)
	probe=sub.add_parser('probe');probe.add_argument('--runner')
	i=sub.add_parser('inspect'); i.add_argument('spirv')
	c=sub.add_parser('compare');common(c);c.add_argument('--base',required=True);c.add_argument('--candidate',required=True);c.add_argument('--manifest',required=True);c.add_argument('--base-revision');c.add_argument('--candidate-revision')
	s=sub.add_parser('smoke');common(s);s.add_argument('--groups',type=int,default=256)
	t=sub.add_parser('selftest');common(t);t.add_argument('--groups',type=int,default=256);t.add_argument('--sensitivity',action='store_true',help='also run deliberate added/removed-work controls')
	v=sub.add_parser('convert');v.add_argument('--dxil',required=True);v.add_argument('--out',required=True);v.add_argument('--budget',type=float,default=30);v.add_argument('command',nargs=argparse.REMAINDER)
	a=p.parse_args()
	try:
		if a.command_name=='probe': print(json.dumps({'devices':devices(find_runner(a.runner))},indent=2)); return 0
		if a.command_name=='inspect': print(json.dumps(inspect_spirv(a.spirv),indent=2)); return 0
		if a.command_name=='convert': convert(a); return 0
		defaults={'quick':(1,5,2),'standard':(4,15,4),'full':(8,30,6)}[a.profile]
		a.blocks=defaults[0] if a.blocks is None else a.blocks; a.samples=defaults[1] if a.samples is None else a.samples; a.warmup=defaults[2] if a.warmup is None else a.warmup
		if not 1<=a.blocks<=16 or not 1<=a.samples<=256 or not 0<=a.warmup<=64 or not math.isfinite(a.budget) or a.budget<=0 or not math.isfinite(a.arm_timeout) or a.arm_timeout<=0:
			raise ValueError('invalid timing budget or profile counts')
		a.deadline=time.monotonic()+a.budget
		if a.command_name in ('smoke','selftest') and not 1<=a.groups<=65535:
			raise ValueError('invalid smoke group count')
		({'smoke':smoke,'selftest':selftest,'compare':compare}[a.command_name])(a); return 0
	except (OSError,ValueError,KeyError,IndexError,RuntimeError,TimeoutError,subprocess.TimeoutExpired) as e:
		print(f'benchmark unavailable or failed: {e}',file=sys.stderr); return 1

if __name__=='__main__':
	sys.exit(main())
