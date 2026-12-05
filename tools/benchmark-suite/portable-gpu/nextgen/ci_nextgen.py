#!/usr/bin/env python3
"""Run the reviewed feature controls with the verified cache; never claim coverage from a skip."""
import argparse
import json
from pathlib import Path
import sys

from common import atomic_json, deadline, execute, execute_json, load, new_output, remaining
from feature_report import classify
from setup_tools import cache_session


def main():
	p = argparse.ArgumentParser(description=__doc__)
	p.add_argument('--repo', required=True, type=Path)
	p.add_argument('--tools', required=True, type=Path)
	p.add_argument('--out', required=True, type=Path)
	p.add_argument('--mode', required=True, choices=('hardware', 'software'))
	p.add_argument('--budget', type=float, default=360)
	a = p.parse_args()
	repo = a.repo.resolve(strict=True)
	out = new_output(a.out)
	end = deadline(a.budget)
	state = {'status': 'running', 'mode': a.mode, 'controls': {}, 'production_coverage': False}
	atomic_json(out/'validation.json', state)
	try:
		with cache_session(a.tools, repo) as (tools, env):
			probe = execute_json([tools['runner'], 'probe'], end, env=env)
			atomic_json(out/'devices.json', probe)
			devices = [d for d in probe['devices'] if d.get('queue_family', -1) >= 0 and
				(d.get('software') is True if a.mode == 'software' else d.get('software') is False and d.get('device_type') in (1, 2))]
			if not devices:
				raise RuntimeError('no renderer of the requested class')
			for name, feature, api in [('subgroup', 'compute_subgroup_arithmetic', 0x401000), ('bindless', 'bounded_nonuniform_storage_array', 0x402000)]:
				if not any(d.get('api_version', 0) >= api and classify(d)[feature] for d in devices):
					state['controls'][name] = {'status': 'unsupported', 'reason': 'required device feature absent'}
					continue
				state['controls'][name] = {'status': 'running'}
				atomic_json(out/'validation.json', state)
				folder = out/name
				execute([sys.executable, Path(__file__).with_name(name+'_smoke.py'), '--runner', tools['runner'],
					'--mode', a.mode, '--out', folder, '--budget', str(remaining(end))], end, cwd=repo, env=env, log=out/(name+'.log'))
				result = load(folder/(name+'-validation.json'))
				if result.get('status') != 'passed' or result.get('evidence') != ('software_execution' if a.mode == 'software' else 'native_device_execution') or result.get('production_shader_coverage') is not False:
					raise ValueError('invalid control evidence: '+name)
				state['controls'][name] = result
		state['status'] = 'complete' if all(x['status'] == 'passed' for x in state['controls'].values()) else 'incomplete_coverage'
	except BaseException as exc:
		state.update(status='failed', reason=str(exc))
		raise
	finally:
		atomic_json(out/'validation.json', state)
	print(json.dumps(state, indent=2))
	# Missing capability is not a pass. CI treats it separately from execution failure.
	return 0 if state['status'] == 'complete' else 5


if __name__ == '__main__':
	sys.exit(main())
