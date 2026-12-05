"""Run the actual #469 native Windows pixel oracle; a skipped test is NOT a pass."""
import argparse
import os
from pathlib import Path
import platform
import re
import sys
from common import atomic_json, deadline, execute, new_output
from mesh_export import REVISION

TEST='emit::tests::edge_flagged_triangles_draw_as_unflagged_ones'


def verdict(text):
	if not re.search(r'test result: ok\. 1 passed;',text):raise ValueError('expected exactly one passing test')
	hardware='hardware: edge-flagged triangles drew' in text
	warp='warp: edge-flagged triangles drew' in text
	return {'hardware_executed':hardware,'warp_executed':warp,'status':'hardware_fixture_passed' if hardware else 'software_fixture_passed' if warp else 'unsupported','gpu_identity':'not recorded by this existing test','scope':'12 real production mesh modes/cases per executing adapter; exact pixel oracle; no timing verdict'}


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',required=True);p.add_argument('--out',required=True);p.add_argument('--trust-pr',action='store_true');p.add_argument('--budget',type=float,default=900);a=p.parse_args()
	if not a.trust_pr:p.error('explicit --trust-pr required')
	if platform.system()!='Windows':p.error('requires native Windows; do not treat Wine or CPU as a native device test')
	repo=Path(a.repo).resolve(strict=True);out=Path(a.out).resolve()
	if out==repo or repo in out.parents:p.error('keep output outside source checkout')
	end=deadline(a.budget)
	if execute(['git','rev-parse','HEAD'],end,cwd=repo).strip()!=REVISION or execute(['git','status','--porcelain'],end,cwd=repo).strip():p.error('use clean detached checkout of '+REVISION)
	out=new_output(out);state={'status':'running','revision':REVISION}
	atomic_json(out/'mesh-native.json',state)
	try:
		env={k:v for k,v in os.environ.items() if not k.startswith(('BENCH_', 'VICTORY_'))};env['VICTORY_D3D12_DEBUG']='1'
		execute(['cargo','test','--locked','--release','-p','victory-shader','--lib',TEST,'--','--exact','--nocapture','--test-threads=1'],end,cwd=repo,env=env,log=out/'test.log')
		state.update(verdict((out/'test.log').read_text(errors='replace')))
		return 0 if state['hardware_executed'] else 5
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'mesh-native.json',state)


if __name__=='__main__':sys.exit(main())
