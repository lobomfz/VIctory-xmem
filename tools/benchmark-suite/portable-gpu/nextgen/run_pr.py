"""Run the existing trusted PR workflow with a verified portable tool cache.
Do not replace native verdicts; produce separate routing and coverage requirements.
"""
import argparse
from contextlib import nullcontext
import os
from pathlib import Path
import re
import subprocess
import sys

from common import atomic_json, deadline, execute, load, new_output, remaining, process
from plan import route
from setup_tools import cache_session


def review_summary(summary,pr,base_pin,quick_only,code):
	if not isinstance(summary,dict):raise ValueError('missing native summary')
	quick=summary.get('quick');standard=summary.get('standard')
	for phase,report in [('quick',quick),('standard',standard)]:
		if report is None:continue
		if not isinstance(report,dict) or type(report.get('pr')) is not int or report['pr']!=pr:raise ValueError('native report belongs to a different PR')
		if any(not isinstance(report.get(k),str) or not re.fullmatch('[a-f0-9]{40}',report[k]) for k in ('base_sha','head_sha')):raise ValueError('comparison did not identify pinned revisions')
		if base_pin and report['base_sha']!=base_pin:raise ValueError('comparison did not use requested baseline')
		if report.get('base_profile')!=phase or report.get('candidate_profile')!=phase:raise ValueError('native report profile differs')
	if quick and standard and any(quick[k]!=standard[k] for k in ('base_sha','head_sha')):raise ValueError('native revisions changed between profiles')
	latest=standard or quick
	if code:return latest,False
	status=summary.get('status')
	if status=='complete':
		valid=bool(quick and standard and not quick_only)
	elif status=='quick_only':
		valid=bool(quick and standard is None and (quick_only or quick.get('verdict',{}).get('status')=='not_applicable'))
	else:valid=False
	if not valid:raise ValueError('successful process did not produce a valid completed native comparison')
	for phase in (quick,standard):
		if phase is not None and (phase.get('compatible') is not True or phase.get('verdict',{}).get('status') not in ('not_applicable','inconclusive','improved','regressed','mixed','no_detected_difference') or type(phase.get('exit_code')) is not int or phase['exit_code']!=0):
			raise ValueError('successful process contains a failed or invalid native phase')
	return latest,True


def main():
	p=argparse.ArgumentParser(description=__doc__)
	p.add_argument('--repo',required=True,type=Path);p.add_argument('--pr',required=True,type=int);p.add_argument('--pr-repo',default='lobomfz/VIctory-xmem');p.add_argument('--base-commit');p.add_argument('--tools',type=Path);p.add_argument('--out',required=True,type=Path);p.add_argument('--budget',type=int,default=600);p.add_argument('--trust-pr',action='store_true');p.add_argument('--quick-only',action='store_true');p.add_argument('--cpu-only',action='store_true');p.add_argument('--offline',action='store_true');p.add_argument('--mode',choices=('auto','hardware','software'),default='auto')
	a=p.parse_args()
	if not a.trust_pr or a.pr<1 or a.budget<1:p.error('explicit --trust-pr, positive PR and budget required')
	if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+',a.pr_repo):p.error('invalid repository')
	if a.base_commit and not re.fullmatch('[a-f0-9]{40}',a.base_commit):p.error('full base SHA required')
	repo=a.repo.resolve(strict=True);package=repo/'tools/benchmark-suite/portable-gpu';out=new_output(a.out);end=deadline(a.budget)
	state={'status':'running','pr':a.pr,'repository':a.pr_repo,'coverage':'unverified','gameplay_fps':None}
	atomic_json(out/'nextgen-summary.json',state)
	try:
		if not a.cpu_only and not a.tools:raise ValueError('configure a verified tool cache or explicitly select --cpu-only')
		clean_env={k:v for k,v in os.environ.items() if not k.startswith(('BENCH_EXPORT_','BENCH_GIT_'))}
		session=nullcontext(({},clean_env)) if a.cpu_only else cache_session(a.tools,repo)
		with session as (_,env):
			if not a.cpu_only:env['BENCH_VULKAN_MODE']=a.mode
			inner_budget=int(remaining(end))-10
			if inner_budget<1:raise TimeoutError('insufficient budget for benchmark and cleanup reserve')
			cmd=[sys.executable,package/'auto_pr.py','--repo',repo,'--pr',str(a.pr),'--pr-repo',a.pr_repo,'--out',out/'comparison','--budget',str(inner_budget),'--trust-pr']
			for flag in ('quick_only','cpu_only','offline'):
				if getattr(a,flag):cmd.append('--'+flag.replace('_','-'))
			if a.base_commit:cmd+=['--base-commit',a.base_commit]
			code,_=process(cmd,end,cwd=repo,env=env)
			state['exit_code']=code
			summary=load(out/'comparison'/'ai-summary.json')
			state['native_summary_status']=summary.get('status')
			latest,valid=review_summary(summary,a.pr,a.base_commit,a.quick_only,code)
			if latest:
				base,head=latest.get('base_sha'),latest.get('head_sha')
				if not all(isinstance(s,str) and re.fullmatch('[a-f0-9]{40}',s) for s in (base,head)):raise ValueError('comparison did not identify pinned revisions')
				paths=execute(['git','diff','--name-only','-z',base,head,'--'],end,cwd=repo).split('\0')
				diff=execute(['git','diff','--no-ext-diff','--no-textconv','--unified=0',base,head,'--'],end,cwd=repo)
				state.update(base_sha=base,head_sha=head,plan=route([p for p in paths if p],diff),portable_gpu=latest.get('portable_gpu'),native_verdict=latest.get('verdict'))
		state['status']='comparison_complete' if valid else 'comparison_not_complete'
		return code or (0 if valid else 1)
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'nextgen-summary.json',state)


if __name__=='__main__':sys.exit(main())
