"""Isolate the #467 switch from unrelated translator changes. Never waive a failure."""
import argparse
import json
from pathlib import Path
import sys
import os
import re
import time

from common import atomic_json, deadline, execute, load, new_output, process, remaining

BASE = '0fd7614bf0b5507e4d0dfb98b73cf8036b3ff641'
HEAD = 'fb36b971861681053c90e90ac89de65f0ce2dd73'
SWITCH = 'VICTORY_REUSE_GUEST_PAGES'
CLUSTER = 'VICTORY_CLUSTER_GUEST_LOADS'


def inspect_comparison(raw, base, head, left, right, code):
	for name, revision, flag in [('baseline', base, left), ('candidate', head, right)]:
		arm = raw[name]
		if arm['environment']['git_commit'] != revision or arm['profile'] != 'quick':
			raise ValueError(f'{name}: incorrect revision or profile')
		env = raw[name + '_env']
		if f'{SWITCH}={flag}' not in env or f'{CLUSTER}=0' not in env:
			raise ValueError(f'{name}: required isolation switches missing')
	if raw.get('compatible') is not True:
		raise ValueError('incompatible comparison')
	maps = [{r['name']: r for r in raw[side]['benchmarks']} for side in ('baseline', 'candidate')]
	rows = []
	for d in raw['deltas']:
		if not d['name'].startswith('shaders/'):
			continue
		b, c = [m[d['name']] for m in maps]
		be, ce = b.get('extra', {}), c.get('extra', {})
		cases = sorted(k for k in set(be) | set(ce) if k.startswith(('qualifying_case/', 'rejected_case/')))
		rows.append({'name': d['name'], 'baseline_status': d['baseline_status'], 'candidate_status': d['candidate_status'],
			'equivalence': d['equivalence'], 'classification': d['classification'], 'note': d.get('note'),
			'changed_case_digests': {k: {'base':be.get(k), 'candidate':ce.get(k)} for k in cases if be.get(k) != ce.get(k)},
			'rejected_digest_changed': be.get('rejected_digest') != ce.get('rejected_digest')})
	if not rows:
		raise ValueError('no shader workload evidence')
	return {'exit_code':code, 'rows':rows, 'scope':'static shader translation diagnostics; no semantic equivalence or GPU timing claim'}


def main():
	p=argparse.ArgumentParser(description=__doc__)
	p.add_argument('--repo', required=True, type=Path)
	p.add_argument('--out', required=True, type=Path)
	p.add_argument('--binary', required=True, type=Path)
	p.add_argument('--budget', type=float, default=900)
	p.add_argument('--trust-pr', action='store_true')
	p.add_argument('--base-revision', default=BASE, help='full baseline SHA; defaults to the historical comparison')
	p.add_argument('--head-revision', default=HEAD, help='full PR SHA; defaults to the historical comparison')
	a=p.parse_args()
	if not a.trust_pr:p.error('explicit --trust-pr required to execute the two pinned source revisions')
	if any(not re.fullmatch(r'[0-9a-f]{40}', rev) for rev in (a.base_revision, a.head_revision)) or a.base_revision == a.head_revision:
		p.error('use two distinct full lowercase commit SHAs')
	base_revision, head_revision = a.base_revision, a.head_revision
	cases = (
		('revision_off_off', base_revision, head_revision, '0', '0'),
		('switch_only', head_revision, head_revision, '0', '1'),
		('original_comparison', base_revision, head_revision, '0', '1'),
	)
	repo=a.repo.resolve(strict=True);binary=a.binary.resolve(strict=True)
	if a.out.resolve().is_relative_to(repo):p.error('keep diagnosis outside checkout')
	out=new_output(a.out);end=deadline(a.budget)
	state={'status':'running', 'base':base_revision, 'head':head_revision, 'comparisons':{}, 'semantic_parity':'unverified', 'gameplay_fps':None}
	atomic_json(out/'diagnosis.json',state)
	env={k:v for k,v in os.environ.items() if not k.startswith(('VICTORY_', 'BENCH_'))}
	try:
		for rev in (base_revision, head_revision):
			execute(['git','cat-file','-e',rev+'^{commit}'],end,cwd=repo,env=env)
		execute(['git','merge-base','--is-ancestor',base_revision,head_revision],end,cwd=repo,env=env)
		for name,base,head,left,right in cases:
			folder=out/name;folder.mkdir()
			# Leave a small cleanup reserve and retain every report, including failure code 2.
			budget=int(remaining(end))-5
			if budget<1:raise TimeoutError('diagnosis budget exhausted')
			argv=[binary,'--repo-root',repo,'compare',base,head,'--cpu-only','--quick','--suite','shaders','--blocks','1','--time-limit',str(budget),'--out',folder/'report',
				'--base-env',f'{SWITCH}={left}','--cand-env',f'{SWITCH}={right}','--base-env',f'{CLUSTER}=0','--cand-env',f'{CLUSTER}=0']
			with (folder/'run.log').open('wb') as log:
				code,_=process(argv,end,cwd=repo,env=env,stdout=log)
			raw=load(folder/'report'/'results.json')
			state['comparisons'][name]=inspect_comparison(raw,base,head,left,right,code)
			atomic_json(out/'diagnosis.json',state)
		state['status']='complete_diagnostics'
		state['failed_comparisons']=[name for name,r in state['comparisons'].items() if r['exit_code']!=0 or any(str(row['equivalence']).lower()=='diverged' or str(row['classification']).lower() in ('failedcorrectnessvalidation','failed_correctness_validation') for row in r['rows'])]
		return 2 if state['failed_comparisons'] else 0
	except (Exception,KeyboardInterrupt) as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'diagnosis.json',state)


if __name__=='__main__':sys.exit(main())
