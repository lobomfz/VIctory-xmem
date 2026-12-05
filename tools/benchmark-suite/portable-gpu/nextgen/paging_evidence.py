"""Verify actual production page-fixture data and raw arms before reporting coverage.

This never upgrades CPU equivalence, a static count, or GPU timing to a PR-wide verdict.
"""
import hashlib
import json
from pathlib import Path
import struct
import math

try:
	from .guest_page_oracle import FIXTURES, memory_images, PAGE_BYTES, FIRST_PAGE, LANES
	from .spirv import inspect
except ImportError:  # standalone tests/scripts put nextgen itself on sys.path
	from guest_page_oracle import FIXTURES, memory_images, PAGE_BYTES, FIRST_PAGE, LANES
	from spirv import inspect


def sha(data):
	return hashlib.sha256(data).hexdigest()


def file_bytes(path, root, limit=64 * 1024 * 1024):
	path, root = Path(path), Path(root).resolve(strict=True)
	if path.is_symlink() or not path.is_file() or not path.resolve(strict=True).is_relative_to(root):
		raise ValueError(f'unsafe or missing evidence file: {path.name}')
	if path.stat().st_size > limit:
		raise ValueError(f'evidence file too large: {path.name}')
	return path.read_bytes()


def load(path, root):
	return json.loads(file_bytes(path, root))


def expected_fixture(label, groups):
	"""Independent expected bytes for every input/output, including untouched buffers."""
	name = label.removeprefix('portable-')
	if name not in FIXTURES or label != 'portable-' + name:
		raise ValueError('unknown production paging fixture')
	guest, offsets = FIXTURES[name]
	before, after = memory_images(groups, offsets)
	directory = bytearray((FIRST_PAGE + groups + 2) * 8)
	for page in range(groups + 1):
		struct.pack_into('<II', directory, (FIRST_PAGE + page) * 8, 1, page * PAGE_BYTES)
	buffers = {'null.bin': bytes(PAGE_BYTES), 'pages.bin': before, 'expected.bin': after,
		'user.bin': bytes(16), 'faults.bin': bytes(4096 * 4), 'directory.bin': directory}
	bindings = [
		{'set': 0, 'binding': 0, 'element': 0, 'type': 'storage', 'input': 'null.bin', 'expected': 'null.bin'},
		{'set': 0, 'binding': 0, 'element': 1, 'type': 'storage', 'input': 'pages.bin', 'expected': 'expected.bin'},
		{'set': 0, 'binding': 1, 'type': 'uniform', 'input': 'user.bin', 'expected': 'user.bin'},
		{'set': 1, 'binding': 253, 'type': 'storage', 'input': 'faults.bin', 'expected': 'faults.bin'},
		{'set': 1, 'binding': 254, 'type': 'storage', 'input': 'directory.bin', 'expected': 'directory.bin'},
	]
	return guest, bindings, buffers


def binding_key(b):
	return (f"{b['set']}-" if b['set'] else '') + str(b['binding']) + (f"_e{b['element']}" if 'element' in b else '')


def recompute_timing(raw):
	"""Re-evaluate recorded samples and the producer's quality gates, not current host state."""
	from bench import paired_summary, timestamp_quality
	i = raw['identity']
	blocks, device, kind = raw['blocks'], i['device'], raw['evidence']
	period = device.get('timestamp_period_ns', 0)
	if type(period) not in (int, float) or not math.isfinite(period) or period < 0:
		raise ValueError('invalid paging timestamp period')
	timestamps = paired_summary(blocks, 'timestamp_ms', balanced=True, resolution_ms=period / 1e6)
	timestamps['measurement_scope'] = 'device_queue_timestamp_interval'
	wall = paired_summary(blocks, 'submit_wall_ms', balanced=True)
	wall['measurement_scope'] = 'host_submit_and_fence_wait_only'
	if kind != 'native_device_execution':
		for stats in (timestamps, wall):
			stats['raw_statistical_classification'] = stats['classification']
			stats['classification'] = 'descriptive_renderer_only' if 'paired_change_pct' in stats else 'unavailable'
	elif 'baseline_median_ms' in timestamps:
		if min(timestamps['baseline_median_ms'], timestamps['candidate_median_ms']) < 20 * period / 1e6:
			timestamps['classification'] = 'inconclusive_resolution'
	quality = timestamp_quality(blocks, device)
	placements = [tuple(arm.get('buffer_memory_flags') or []) for block in blocks for arm in block]
	if len(set(placements)) > 1:
		quality = 'inconclusive_memory_placement'
	if any(i['icd_environment'].get(k) for k in ('VK_INSTANCE_LAYERS', 'VK_LOADER_LAYERS_ENABLE')):
		quality = 'diagnostic_layers_enabled'
	if raw['resumed_session']:
		quality = 'inconclusive_resumed_session'
	if quality:
		key = 'classification' if kind == 'native_device_execution' else 'raw_statistical_classification'
		timestamps[key] = quality
	if raw['identical_spirv']:
		for stats in (timestamps, wall):
			stats['calibration_classification'] = stats['classification']
			stats['classification'] = 'identical_spirv_control'
	return timestamps, wall, quality


def same_stats(expected, actual):
	# A report can be re-opened on a different Python/libm build.
	if type(expected) is float:
		return type(actual) in (int, float) and math.isfinite(actual) and math.isclose(expected, actual, rel_tol=1e-9, abs_tol=1e-12)
	if isinstance(expected, dict):
		return isinstance(actual, dict) and expected.keys() == actual.keys() and all(same_stats(v, actual[k]) for k, v in expected.items())
	if isinstance(expected, list):
		return isinstance(actual, list) and len(expected) == len(actual) and all(same_stats(a, b) for a, b in zip(expected, actual))
	return type(expected) is type(actual) and expected == actual


def verify_raw_arms(sidecar, root, manifest, summary, raw, hashes, expected):
	"""Revalidate a completed production pair against reconstructed oracle bytes."""
	run = root / 'comparison'
	i = raw['identity']
	if i.get('data_sha256') != hashes or i.get('fixture_sha256') != sha(file_bytes(sidecar / 'oracle' / 'manifest.json', sidecar)):
		raise ValueError('portable oracle identity differs')
	if load(run / 'attempt.json', sidecar).get('status') != 'complete':
		raise ValueError('portable attempt did not complete')
	blocks = raw.get('blocks')
	count = raw.get('completed_blocks')
	profiles = {'quick': (1, 5, 2), 'standard': (4, 15, 4), 'full': (8, 30, 6)}
	profile = i.get('profile')
	if profile not in profiles or type(count) is not int or not isinstance(blocks, list) or len(blocks) != count:
		raise ValueError('invalid portable profile or block count')
	planned = profiles[profile]
	requested = dict(zip(('blocks', 'samples', 'warmup'), planned))
	if i.get('requested') != requested or raw.get('requested_profile_counts') != requested or summary.get('requested_profile_counts') != requested:
		raise ValueError('requested paging profile counts differ')
	actual = (1, min(planned[1], 5), min(planned[2], 2)) if raw.get('identical_spirv') is True else planned
	if (count, i.get('samples'), i.get('warmup')) != actual or i.get('blocks') != count:
		raise ValueError('incomplete portable profile')
	counts = {'blocks': count, 'samples': actual[1], 'warmup': actual[2]}
	schedule = ['ABBA' if n % 2 == 0 else 'BAAB' for n in range(count)]
	if (raw.get('schedule') != schedule or raw.get('executed_profile_counts') != counts
		or summary.get('executed_profile_counts') != counts or raw.get('resumed_session') is not False):
		raise ValueError('portable schedule differs or was resumed')
	checkpoint = load(run / 'checkpoint.json', sidecar)
	if checkpoint.get('version') != 5 or checkpoint.get('identity') != i or checkpoint.get('blocks') != blocks:
		raise ValueError('portable checkpoint differs from raw report')
	device = i['device']
	if type(device.get('software')) is not bool or type(device.get('device_type')) is not int:
		raise ValueError('invalid portable device classification')
	kind = 'software_execution' if device['software'] else 'native_device_execution' if device['device_type'] in (1, 2) else 'unknown_device_execution'
	if raw.get('evidence') != kind or summary.get('evidence') != kind:
		raise ValueError('portable device classification differs')
	bits = device.get('timestamp_bits')
	if type(bits) is not int or not 0 <= bits <= 64:
		raise ValueError('invalid timestamp bits')
	seen = set()
	for n, block in enumerate(blocks):
		if not isinstance(block, list) or len(block) != 4:
			raise ValueError('incomplete portable paired block')
		order = (0, 1, 1, 0) if n % 2 == 0 else (1, 0, 0, 1)
		for index, (arm, side) in enumerate(zip(block, order)):
			if (arm.get('shader_sha256') != i[('base', 'candidate')[side]]['sha256']
				or arm.get('device_info') != device or arm.get('correctness') != 'exact_bytes'
				or arm.get('output_sha256') != expected):
				raise ValueError('portable arm identity or output digest differs')
			for key, num in [('timestamp_ms', actual[1] if bits else 0), ('submit_wall_ms', actual[1])]:
				values = arm.get(key)
				if not isinstance(values, list) or len(values) != num or any(type(v) not in (int, float) or not math.isfinite(v) or v < 0 for v in values):
					raise ValueError('invalid portable raw samples')
			from bench import validate_runner_metrics
			validate_runner_metrics(arm, manifest)
			rel = Path(arm['artifact_dir'])
			if rel.is_absolute() or len(rel.parts) != 2 or not rel.parts[0].startswith(f'block-{n:02d}-') or rel.parts[1] != str(index):
				raise ValueError('invalid portable artifact path')
			folder = run / rel
			if folder.is_symlink() or folder.parent.is_symlink() or folder.resolve(strict=True) in seen:
				raise ValueError('duplicate or symlinked portable arm')
			seen.add(folder.resolve(strict=True))
			if load(folder / 'result.json', sidecar) != arm:
				raise ValueError('portable arm report differs')
			for key, digest in expected.items():
				if sha(file_bytes(folder / f'{key}.bin', sidecar)) != digest:
					raise ValueError(f'portable raw output differs: {key}')
	timestamps, wall, quality = recompute_timing(raw)
	for key, expected_value in (('timestamp_comparison', timestamps), ('wall_comparison', wall), ('timestamp_quality', quality)):
		if not same_stats(expected_value, raw.get(key)) or not same_stats(expected_value, summary.get(key)):
			raise ValueError(f'portable timing evidence differs from raw arms: {key}')
	return len(seen)


def verify_root_uav(sidecar, summary, raw, provenance, root=None):
	"""Check the exact reviewed root UAV fixture, not a caller-supplied oracle."""
	from root_uav_fixture import GUEST_SHA256
	sidecar = Path(sidecar).resolve(strict=True)
	root = Path(root) if root is not None else sidecar / 'comparison'
	oracle = sidecar / 'oracle'
	manifest = load(oracle / 'manifest.json', sidecar)
	bindings = [
		{'set': 0, 'binding': 0, 'type': 'uniform', 'input': 'user.bin', 'expected': 'user.bin'},
		{'set': 1, 'binding': 0, 'type': 'storage', 'input': 'uav-in.bin', 'expected': 'uav-expected.bin'},
	]
	if (summary.get('fixture') != 'portable-root_uav' or provenance.get('fixture') != 'portable-root_uav'
		or manifest.get('protocol') != 1 or manifest.get('entry', 'main') != 'main'
		or manifest.get('local_size') != [32, 1, 1] or manifest.get('groups_x') != 1
		or manifest.get('bindings') != bindings or manifest.get('guest_sha256') != GUEST_SHA256
		or provenance.get('guest_sha256') != GUEST_SHA256):
		raise ValueError('root UAV manifest does not match the reviewed independent fixture')
	canary = 0xA6A7A8A9
	buffers = {
		'user.bin': struct.pack('<4I', 0, 0, 16, 0),
		'uav-in.bin': struct.pack('<40I', *([canary] * 40)),
		'uav-expected.bin': struct.pack('<40I', *([canary] * 4 + list(range(1, 33)) + [canary] * 4)),
	}
	for name, data in buffers.items():
		if file_bytes(oracle / name, sidecar) != data:
			raise ValueError(f'root UAV input or oracle differs: {name}')
	hashes = {f'{binding_key(b)}/{kind}': sha(buffers[b[kind]]) for b in bindings for kind in ('input', 'expected')}
	expected = {binding_key(b): hashes[f'{binding_key(b)}/expected'] for b in bindings}
	identity = raw['identity']
	if provenance.get('oracle_data_sha256') != hashes or provenance.get('manifest_sha256') != identity.get('fixture_sha256'):
		raise ValueError('root UAV provenance differs from independent oracle')
	for side in ('base', 'candidate'):
		digest = sha(file_bytes(root / f'{side}.spv', sidecar))
		arm = provenance['arms'][side]
		if (digest != summary[side + '_sha256'] or digest != identity[side]['sha256']
			or digest != arm['spirv_sha256'] or arm['guest_sha256'] != GUEST_SHA256
			or arm['export_blake3_verified'] is not True
			or arm['revision'] != identity[side + '_revision']
			or arm['revision'] != summary[side + '_revision']):
			raise ValueError('root UAV shader or export provenance differs')
	if (raw.get('identical_spirv') is not (summary['base_sha256'] == summary['candidate_sha256'])
		or summary.get('identical_spirv') is not raw['identical_spirv']
		or summary.get('device') != identity['device']
		or raw.get('correctness') != 'exact_bytes_against_manifest_oracle'
		or summary.get('correctness') != raw['correctness'] or summary.get('status') != 'complete'):
		raise ValueError('root UAV execution identity differs')
	count = verify_raw_arms(sidecar, root, manifest, summary, raw, hashes, expected)
	return {'verified_raw_arms': count, 'correctness': 'verified_raw_bytes_against_independent_root_uav_oracle'}


def verify_paging(sidecar, summary, raw, provenance):
	"""Read the independently reconstructible oracle, all raw arms and output files."""
	sidecar = Path(sidecar).resolve(strict=True)
	root = sidecar / 'comparison'
	oracle = sidecar / 'oracle'
	manifest_path = oracle / 'manifest.json'
	manifest = load(manifest_path, sidecar)
	label = summary['fixture']
	groups = manifest.get('groups_x')
	guest, bindings, buffers = expected_fixture(label, groups)
	if (manifest.get('protocol') != 1 or manifest.get('entry') != 'main'
		or manifest.get('local_size') != [LANES, 1, 1] or manifest.get('bindings') != bindings
		or manifest.get('guest_sha256') != guest or provenance.get('guest_sha256') != guest):
		raise ValueError('paging manifest does not match the reviewed independent fixture')
	for name, data in buffers.items():
		if file_bytes(oracle / name, sidecar) != data:
			raise ValueError(f'paging input or oracle differs: {name}')
	hashes = {f'{binding_key(b)}/{kind}': sha(buffers[b[kind]]) for b in bindings for kind in ('input', 'expected')}
	expected = {binding_key(b): hashes[f'{binding_key(b)}/expected'] for b in bindings}
	verified_arms = verify_raw_arms(sidecar, root, manifest, summary, raw, hashes, expected)
	# This only reports static direct OpLoad sites in exact executed shaders.
	base, cand = [inspect(root / f'{side}.spv') for side in ('base', 'candidate')]
	if (base['sha256'], cand['sha256']) != (summary['base_sha256'], summary['candidate_sha256']):
		raise ValueError('paging static shader identity differs')
	before, after = [item['direct_descriptor_loads'].get('1:254', 0) for item in (base, cand)]
	if before < 1 or after < 1 or (label.endswith('_crossing') and after < 2):
		raise ValueError('missing direct page-directory access or crossing guard')
	return {'groups_x': groups, 'lanes_per_group': LANES, 'verified_raw_arms': verified_arms,
		'base_directory_load_sites': before, 'candidate_directory_load_sites': after,
		'directory_reuse_observed': after < before, 'scope': 'static direct SPIR-V directory load sites, not hardware transactions',
		'correctness': 'verified_raw_bytes_against_independent_paging_oracle'}
