#!/usr/bin/env python3
"""Exercise the actual production DXIL -> SPIR-V -> Vulkan path, not a control shader."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

import bench

FIXTURE = 'portable-root_uav'
CONVERTER_ID = 'b540c8a2484eecc7c2155994c806bbd8a8706f41'


def run(cmd, repo, env=None, timeout=180, check=True):
	return subprocess.run([str(x) for x in cmd], cwd=repo, env=env, timeout=timeout, check=check)


def main():
	p = argparse.ArgumentParser(description=__doc__)
	p.add_argument('--repo', required=True, type=Path)
	p.add_argument('--binary', required=True, type=Path)
	p.add_argument('--runner', required=True, type=Path)
	p.add_argument('--converter', required=True, type=Path)
	p.add_argument('--out', required=True, type=Path)
	p.add_argument('--mode', choices=('hardware', 'software'), required=True)
	a = p.parse_args()
	repo = a.repo.resolve(strict=True)
	binary, runner, converter = (path.resolve(strict=True) for path in (a.binary, a.runner, a.converter))
	out = a.out.resolve()
	if out == repo or repo in out.parents:
		raise ValueError('put validation artifacts outside the clean repository')
	out.mkdir(parents=True, exist_ok=False)
	revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=repo, text=True).strip()
	env = {k:v for k,v in os.environ.items() if not k.startswith(('BENCH_', 'VICTORY_'))}
	env['PYTHONDONTWRITEBYTECODE'] = '1'
	package = Path(__file__).resolve().parent
	exports = {}
	for arm in ('base', 'candidate'):
		arm_env = dict(env, BENCH_EXPORT_DXIL_DIR=str(out/arm), BENCH_EXPORT_DXIL_FIXTURE=FIXTURE)
		if arm == 'base':
			arm_env['VICTORY_SHADER_OPT'] = '0'
		run([binary, '--repo-root', repo, '--quick', '--cpu-only', '--suite', 'shaders', '--out', out/(arm+'-cpu')], repo, arm_env)
		matches = sorted(p for p in (out/arm).iterdir() if (p/'index.tsv').is_file())
		if len(matches) != 1:
			raise RuntimeError(f'{arm}: expected exactly one complete export')
		exports[arm] = matches[0]
	run([sys.executable, package/'root_uav_fixture.py', exports['base']/(FIXTURE+'.guest.bin'), out/'oracle'], repo, env)
	pair = out/'production'
	run([sys.executable, package/'production_pair.py',
		'--base-export', exports['base'], '--candidate-export', exports['candidate'],
		'--base-revision', revision, '--candidate-revision', revision,
		'--fixture', FIXTURE, '--manifest', out/'oracle'/'manifest.json',
		'--converter-id', CONVERTER_ID, '--runner', runner, '--mode', a.mode,
		'--profile', 'quick', '--budget', '120', '--out', pair, '--',
		converter, '{input}', '--output', '{output}', '--validate', '--ssbo-uav', '--ssbo-srv', '--no-bda'], repo, env)
	report = json.loads((pair/'ai-summary.json').read_text())
	raw = json.loads((pair/'comparison'/'results.json').read_text())
	expected_evidence = 'software_execution' if a.mode == 'software' else 'native_device_execution'
	if (report['status'] != 'complete' or report['fixture'] != FIXTURE
		or report['base_revision'] != revision or report['candidate_revision'] != revision
		or report['evidence'] != expected_evidence or report['correctness'] != 'exact_bytes_against_manifest_oracle'
		or raw['correctness'] != report['correctness'] or raw['evidence'] != expected_evidence):
		raise RuntimeError('missing or inconsistent production execution evidence')
	if report['identical_spirv'] or report['base_sha256'] == report['candidate_sha256']:
		raise RuntimeError('known shader optimization control did not change SPIR-V')
	# Read back every arm and its independently reconstructed oracle before reporting.
	from nextgen.paging_evidence import verify_root_uav
	provenance = json.loads((pair/'production-provenance.json').read_text())
	verified = verify_root_uav(out, report, raw, provenance, root=pair)
	if verified['verified_raw_arms'] != 4:
		raise RuntimeError('incomplete production raw execution evidence')
	# Deliberately break a single byte in the independent oracle; the same real
	# production binaries must fail. Do not treat arbitrary process failure as success.
	import shutil
	bad = out/'wrong-oracle'
	shutil.copytree(out/'oracle', bad)
	expected = bad/'uav-expected.bin'
	data = bytearray(expected.read_bytes())
	data[16] ^= 1
	expected.write_bytes(data)
	negative = out/'negative'
	result = run([sys.executable, package/'bench.py', 'compare', '--base', pair/'base.spv',
		'--candidate', pair/'candidate.spv', '--manifest', bad/'manifest.json',
		'--base-revision', revision, '--candidate-revision', revision, '--runner', runner,
		'--profile', 'quick', '--mode', a.mode, '--out', negative, '--budget', '45'], repo, env, check=False)
	attempt = json.loads((negative/'attempt.json').read_text())
	if result.returncode == 0 or attempt.get('status') != 'incomplete_or_failed' or 'correctness failure: binding ' not in attempt.get('reason', '') or 'differs from independent oracle' not in attempt.get('reason', ''):
		raise RuntimeError('deliberately wrong production output was not explicitly rejected')
	negative_summary = json.loads((negative/'ai-summary.json').read_text())
	if (negative/'results.json').exists() or negative_summary.get('status') != 'incomplete_or_failed' or negative_summary.get('timing_verdict') is not None:
		raise RuntimeError('negative control left success artifacts')
	bench.atomic_json(out/'validation.json', {'status':'passed', 'revision':revision, 'fixture':FIXTURE,
		'evidence':expected_evidence, 'distinct_spirv':True, 'negative_oracle_rejected':True,
		'performance_claim':None, 'verified_raw_arms':verified['verified_raw_arms'], 'coverage':'one production compute fixture'})
	print((out/'validation.json').read_text())
	return 0


if __name__ == '__main__':
	sys.exit(main())
