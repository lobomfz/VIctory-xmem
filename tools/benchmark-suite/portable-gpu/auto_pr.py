#!/usr/bin/env python3
"""Run existing #322 Quick/Standard profiles without reading long logs."""
import argparse
import json
import math
import os
import re
import shlex
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path
from bench import atomic_json, digest, execute, renderer_lock
import verdict
from nextgen.pr_integration import comparable_env, portable_roots, pr_locks, same_portable_phase

HERE=Path(__file__).resolve().parent


def metric_number(value):
	if type(value) is int:
		return value
	if type(value) is float:
		return value if math.isfinite(value) else None
	if isinstance(value,str) and re.fullmatch(r'-?\d+',value):
		return int(value)
	if isinstance(value,str):
		try:
			parsed=float(value)
			return parsed if math.isfinite(parsed) else None
		except ValueError:
			pass
	return None


def supplemental_metrics(base,candidate):
	# descriptive counters only, never confidence intervals or predicted FPS
	if not base or not candidate: return {}
	if base.get('status')!='passed' or candidate.get('status')!='passed': return {}
	if base.get('workload_version')!=candidate.get('workload_version') or base.get('seed')!=candidate.get('seed'): return {}
	if base.get('measured_iters')!=candidate.get('measured_iters'): return {}
	out={}
	for section in ('extra','micro_metrics','frame_metrics'):
		a=base.get(section) or {}; b=candidate.get(section) or {}
		if not isinstance(a,dict) or not isinstance(b,dict):continue
		for key in sorted(a.keys() & b.keys()):
			if section=='extra' and not re.search(r'dxil|instruction|load|handle|alloc|bytes|copy|copies|lookup|register|vram|rss|latency|wait|throughput|slot|page|dispatch|hit|miss|eligible|rejected',key,re.I):continue
			if 'fps' in key.lower():continue
			x=metric_number(a[key]);y=metric_number(b[key])
			if x is None or y is None or x==y:continue
			# preserve exact integer counts (including counters above 2^53)
			out[f'{section}.{key}']={'baseline':x,'candidate':y,'change':y-x}
			if len(out)>=24:return out
	return out


def paired_evidence(report, row, base, candidate):
	# Audit the original Rust protocol: 2 medians per arm per ABBA block.
	# Recompute the log ratio and a conservative interval, never trust a label alone.
	if not base or not candidate:
		return 'missing raw workload evidence',None
	if any(x.get('status')!='passed' or x.get('correctness_ok') is not True for x in (base,candidate)):
		return 'raw workload did not pass correctness',None
	if row.get('equivalence')=='identical' and (not base.get('correctness_digest') or base.get('correctness_digest')!=candidate.get('correctness_digest')):
		return 'identical output claim lacks matching digest',None
	if not all(base.get(k) is not None and base.get(k)==candidate.get(k) for k in ('workload_version','seed','measured_iters','warmup_iters','is_gpu')):
		return 'workload identities or counts differ',None
	if base.get('is_gpu')!=row.get('is_gpu'):
		return 'workload GPU scope differs',None
	runs=report.get('rounds')
	# Rust reports runs per arm, not complete four-run blocks.
	n=runs//2 if type(runs) is int and runs%2==0 else 0
	if not 1<=n<=1024 or report.get('interleaved') is not True or report.get('schedule')!=['A','B','B','A']*n:
		return 'missing complete ABBA schedule',None
	medians=[]
	for arm in (base,candidate):
		v=arm.get('run_medians_ms'); samples=arm.get('samples_ms'); count=arm.get('measured_iters')
		if not isinstance(v,list) or len(v)!=2*n or not all(verdict.finite_number(x) and x>0 for x in v):
			return 'missing or invalid run medians',None
		if type(count) is not int or count<2*n or count%(2*n) or not isinstance(samples,list) or len(samples)!=count or not all(verdict.finite_number(x) and x>0 for x in samples):
			return 'missing or invalid raw timing samples',None
		step=count//(2*n)
		if any(not math.isclose(x,statistics.median(samples[i*step:(i+1)*step]),rel_tol=1e-6,abs_tol=1e-12) for i,x in enumerate(v)):
			return 'run medians do not match raw samples',None
		medians.append(v)
	a,b=medians
	logs=[math.log((b[i]+b[i+1])/2)-math.log((a[i]+a[i+1])/2) for i in range(0,len(a),2)]
	mean=statistics.mean(logs); change=100*math.expm1(mean)
	if not verdict.finite_number(row.get('change_pct')) or not math.isclose(change,row['change_pct'],rel_tol=1e-6,abs_tol=1e-6):
		return 'paired change does not match raw samples',None
	if n<4:return 'fewer than four paired blocks',None
	ci=row.get('confidence') or {};lo,hi=ci.get('ci_low_pct'),ci.get('ci_high_pct')
	if ci.get('blocks')!=n or not all(map(verdict.finite_number,(lo,hi))) or not lo<=change<=hi:
		return 'invalid reported confidence interval',None
	critical=[None,12.706,4.303,3.182,2.776,2.571,2.447,2.365,2.306,2.262,2.228,2.201,2.179,2.160,2.145,2.131][min(n-1,15)]
	se=statistics.stdev(logs)/math.sqrt(n)
	lo=min(lo,100*math.expm1(mean-critical*se));hi=max(hi,100*math.expm1(mean+critical*se))
	drifts=[abs(100*(v[i+1]/v[i]-1)) for v in medians for i in range(0,len(v),2)]
	if max(drifts)>15 or statistics.median(drifts)>5:
		return 'host drift exceeds review limit',[lo,hi]
	return None,[lo,hi]


def compact(report):
	if not isinstance(report.get('deltas'),list) or 'compatible' not in report:
		raise ValueError('not a #322 comparison report')
	rows=[]
	def benchmark_index(side):
		items=report.get(side,{}).get('benchmarks',[])
		index={}
		for item in items:
			key=item['name']
			if key in index:raise ValueError('duplicate workload name in native comparison')
			index[key]=item
		return index
	base_benches=benchmark_index('baseline');cand_benches=benchmark_index('candidate')
	seen=set()
	for d in report['deltas']:
		row={k:d.get(k) for k in ('name','suite','is_gpu','baseline_status','candidate_status','baseline_median_ms','candidate_median_ms','change_pct','confidence','equivalence','classification','note')}
		if not row['name'] or row['name'] in seen:raise ValueError('duplicate or missing delta workload name')
		seen.add(row['name'])
		a,b=base_benches.get(row['name']),cand_benches.get(row['name'])
		if any(item is not None and (item.get('status') in ('error','failed_correctness') or (item.get('status')=='passed' and item.get('correctness_ok') is False)) for item in (a,b)) or (a and b and a.get('extra',{}).get('rejected_digest') is not None and b.get('extra',{}).get('rejected_digest') is not None and a['extra']['rejected_digest']!=b['extra']['rejected_digest']):
			row['classification']='Failed correctness validation'
		if row['is_gpu']:
			# use per-workload evidence, not the host's default GPU label
			ax,bx=(a or {}).get('extra',{}),(b or {}).get('extra',{})
			keys=('gpu_mode','gpu_adapter','gpu_device_id','gpu_workload','time_source')
			matched=all(ax.get(k) and ax.get(k)==bx.get(k) for k in keys)
			software_label=matched and any(x in ax['gpu_adapter'].lower() for x in ('warp','llvmpipe','lavapipe','swiftshader','basic render driver','software'))
			row['execution_kind']='native_device_execution' if matched and ax['gpu_mode']=='hardware' and 'timestamp' in ax['time_source'] and not software_label else 'software_execution' if matched and (ax['gpu_mode']=='software' or software_label) else 'unknown_device_execution'
		else:row['execution_kind']='cpu_or_static'
		if row['baseline_status']=='passed' and row['candidate_status']=='passed':
			row['review_gate'],row['review_ci95_pct']=paired_evidence(report,row,a,b)
			if row['is_gpu'] and report.get('baseline',{}).get('environment',{}).get('driver_info')!=report.get('candidate',{}).get('environment',{}).get('driver_info'):
				row['review_gate']='GPU driver changed between arms'
		if report.get('compatible') is True and verdict.normalized(row['classification']) not in ('unsupported','failed_correctness_validation'):
			extra=supplemental_metrics(base_benches.get(row['name']),cand_benches.get(row['name']))
			if extra:row['descriptive_metrics']=extra
		rows.append(row)
	cov=report.get('coverage') or {}
	pr=report.get('pr_info') or {}
	base=report.get('baseline',{}).get('environment',{})
	cand=report.get('candidate',{}).get('environment',{})
	result={'compatible':report['compatible'],'reason':report.get('incompatibility_reason'),'pr':pr.get('number'),'base_sha':pr.get('base_sha',base.get('git_commit')),'head_sha':pr.get('head_sha',cand.get('git_commit')),
		'rounds':report.get('rounds'),'interleaved':report.get('interleaved'),'schedule':report.get('schedule',[]),'base_profile':report.get('baseline',{}).get('profile'),'candidate_profile':report.get('candidate',{}).get('profile'),'base_env':report.get('baseline_env',[]),'candidate_env':report.get('candidate_env',[]),'coverage':{k:cov.get(k) for k in ('status','code_files_total','code_files_covered','code_files_verified','activation','summary')},
		'host':{k:cand.get(k) for k in ('os','arch','cpu_model','gpu_backend','gpu_device','driver_info','rustc_version')},'rows':rows,
		'gameplay_fps':None,'note':'Synthetic results; no gameplay FPS inference.'}
	host_keys=('os','arch','cpu_model','cpu_cores','total_ram_bytes','rustc_version','build_profile','cpu_only_flag')
	host_differences=[k for k in host_keys if base.get(k)!=cand.get(k)]
	if host_differences:
		result['compatible']=False
		result['reason']='host comparison fields differ: '+', '.join(host_differences)
	if any(env.get('git_commit') and sha!=env['git_commit'] for env,sha in ((base,result['base_sha']),(cand,result['head_sha']))):
		result['compatible']=False;result['reason']='revision metadata differs from benchmark environment'
	if (set(base_benches)|set(cand_benches))-seen:
		result['compatible']=False;result['reason']='comparison omitted raw workloads from delta list'
	result['verdict']=verdict.pr_verdict(result)
	return result


def portable_evidence(folder, result):
	"""Attach scope-limited sidecar evidence, without upgrading the native verdict."""
	folder=Path(folder)
	try:
		roots=portable_roots(folder)
	except (OSError,ValueError) as e:
		return {'status':'invalid','reason':str(e)}
	if not roots:return {'status':'not_run'}
	if len(roots)!=1:return {'status':'invalid','reason':'multiple portable sidecars'}
	sidecar,expected_fixture=roots[0]
	root=sidecar/'comparison'
	try:
		summary=json.loads((root/'ai-summary.json').read_text(encoding='utf-8'))
		raw=json.loads((root/'comparison'/'results.json').read_text(encoding='utf-8'))
		provenance=json.loads((root/'production-provenance.json').read_text(encoding='utf-8'))
		identity=raw['identity']
		profile=identity.get('profile')
		if profile not in ('quick','standard','full') or profile!=result.get('base_profile') or profile!=result.get('candidate_profile'):
			raise ValueError('portable profile differs from native comparison')
		if summary['status']!='complete' or summary['fixture']!=expected_fixture or provenance['fixture']!=summary['fixture']:
			raise ValueError('incomplete or unexpected portable fixture')
		if provenance['converter_id']!='b540c8a2484eecc7c2155994c806bbd8a8706f41':
			raise ValueError('unexpected converter revision')
		for side,revision_key,report_key in (('base','base_revision','base_sha'),('candidate','candidate_revision','head_sha')):
			arm=provenance['arms'][side]
			if not re.fullmatch(r'[0-9a-f]{40}',result.get(report_key) or ''):
				raise ValueError('missing pinned native revision')
			if not result[report_key]==summary[revision_key]==identity[revision_key]==arm['revision']:
				raise ValueError('portable and native revisions differ')
			shader=summary[side+'_sha256']
			if not re.fullmatch(r'[0-9a-f]{64}',shader) or not shader==identity[side]['sha256']==arm['spirv_sha256'] or digest(root/(side+'.spv'))!=shader:
				raise ValueError('portable shader identity differs')
			if arm['export_blake3_verified'] is not True or arm['guest_sha256']!=provenance['guest_sha256']:
				raise ValueError('portable export provenance mismatch')
		if identity['fixture_sha256']!=provenance['manifest_sha256'] or identity['data_sha256']!=provenance['oracle_data_sha256']:
			raise ValueError('portable oracle identity differs')
		for key in ('correctness','evidence','identical_spirv','timestamp_comparison'):
			if summary[key]!=raw[key]:raise ValueError('portable summary disagrees with raw report')
		if summary['correctness']!='exact_bytes_against_manifest_oracle':
			raise ValueError('missing exact output oracle')
		identical=summary['base_sha256']==summary['candidate_sha256']
		if summary['identical_spirv'] is not identical or summary['device']!=identity['device']:
			raise ValueError('portable code or device identity differs')
		if summary['evidence'] not in ('native_device_execution','software_execution','unknown_device_execution'):
			raise ValueError('unknown portable execution kind')
		from nextgen.paging_evidence import verify_paging, verify_root_uav
		page_evidence=None
		if expected_fixture=='portable-root_uav':
			fixture_evidence=verify_root_uav(sidecar,summary,raw,provenance)
		else:
			page_evidence=verify_paging(sidecar,summary,raw,provenance)
			fixture_evidence=page_evidence
		return {'status':'reported_fixture_pass','fixture':summary['fixture'],
			'base_sha256':summary['base_sha256'],'candidate_sha256':summary['candidate_sha256'],
			'oracle_sha256':identity['fixture_sha256'],'oracle_data_sha256':identity['data_sha256'],
			'paging_evidence':page_evidence,
			'verified_raw_arms':fixture_evidence['verified_raw_arms'],
			'execution_kind':summary['evidence'],'device':summary['device'],
			'code_comparison':'identical_control' if identical else 'different_spirv',
			'activation':'not_established_for_pr','reported_timing_classification':summary['timestamp_comparison']['classification'],
			'timing_verification':'recomputed_from_raw_arms',
			'coverage':'one compute fixture only; no mesh, ray tracing or gameplay coverage',
			'report':(root/'comparison'/'results.json').relative_to(folder).as_posix(),
			'provenance':(root/'production-provenance.json').relative_to(folder).as_posix()}
	except (OSError,ValueError,TypeError,KeyError,AttributeError,RuntimeError,IndexError) as e:
		return {'status':'incomplete_or_invalid','reason':str(e)}


def portable_note(result):
	p=result.get('portable_gpu')
	if not p:return ''
	if p['status']!='reported_fixture_pass':
		return 'Portable GPU: '+p['status']+'. No portable GPU evidence included.'
	note=('Portable GPU: '+p['fixture']+'; '+p['execution_kind']+'; '+p['code_comparison']+
		'; '+('recomputed timing: ' if p.get('timing_verification')=='recomputed_from_raw_arms' else 'reported timing (not recomputed): ')+p['reported_timing_classification']+
		'. One compute fixture only; PR activation, mesh, RT and gameplay coverage not established.')
	if p.get('verified_raw_arms'):
		note+=f" Verified raw arms: {p['verified_raw_arms']}."
	if p.get('paging_evidence'):
		e=p['paging_evidence']
		note+=f" Static directory load sites: {e['base_directory_load_sites']} -> {e['candidate_directory_load_sites']} (not hardware transactions)."
	return note


def summarize(path,exit_code=None):
	r=compact(json.loads(Path(path).read_text(encoding='utf-8')))
	r['portable_gpu']=portable_evidence(Path(path).parent,r)
	if r['portable_gpu']['status'] in ('invalid','incomplete_or_invalid'):
		r['native_verdict']=dict(r['verdict'])
		r['verdict'].update(status='failed',headline='FAILED — portable evidence invalid; no publishable verdict')
	if exit_code is not None:
		r['exit_code']=exit_code
		if exit_code:
			r['verdict']['status']='failed';r['verdict']['headline']=f'FAILED — benchmark process exited {exit_code}; no publishable verdict'
	atomic_json(Path(path).parent/'ai-summary.json',r)
	write_review_report(r,Path(path).parent)
	return r


def budget_left(deadline):
	left=math.floor(deadline-time.monotonic())
	if left<1: raise TimeoutError('overall budget exhausted')
	return left


def run_logged(cmd,cwd,log,deadline,env=None):
	# isolate the child tree so a timeout does not leave Cargo or benchmark children running
	with log.open('w',encoding='utf-8') as f:
		options={'creationflags':subprocess.CREATE_NEW_PROCESS_GROUP} if os.name=='nt' else {'start_new_session':True}
		p=subprocess.Popen([str(x) for x in cmd],cwd=cwd,env=env,stdout=f,stderr=subprocess.STDOUT,**options)
		try:
			return p.wait(timeout=budget_left(deadline))
		except (TimeoutError,subprocess.TimeoutExpired,KeyboardInterrupt):
			if os.name=='nt':
				try: subprocess.run(['taskkill','/PID',str(p.pid),'/T','/F'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=5,check=False)
				except (OSError,subprocess.TimeoutExpired): pass
				if p.poll() is None: p.kill()
			else:
				try: os.killpg(p.pid,signal.SIGKILL)
				except ProcessLookupError: pass
			p.wait(timeout=5)
			raise


def assess(report):
	# no Quick timing gate: a CPU result cannot disqualify an untested GPU change
	if not report or report.get('compatible') is not True:
		return 'invalid'
	if report.get('portable_gpu',{}).get('status') in ('invalid','incomplete_or_invalid'):
		return 'failed_correctness_or_execution'
	if not all(re.fullmatch(r'[0-9a-f]{40}',report.get(k) or '') for k in ('base_sha','head_sha')):
		return 'invalid'
	rows=report.get('rows',[])
	for d in rows:
		if any(d.get(k) in ('failed_correctness','error') for k in ('baseline_status','candidate_status')) or verdict.normalized(d.get('classification'))=='failed_correctness_validation' or d.get('equivalence')=='diverged':
			return 'failed_correctness_or_execution'
	if verdict.normalized(report['coverage']['status']) in ('documentation_only','no_changed_runtime_code'):
		return 'documentation_only'
	if not any(d.get('baseline_status')=='passed' and d.get('candidate_status')=='passed' and verdict.normalized(d.get('classification')) not in ('unsupported','failed_correctness_validation') for d in rows):
		return 'no_comparable_workloads'
	return 'comparable'


def run_pr(a):
	if not a.trust_pr:
		raise ValueError('benchmark builds execute code from both revisions; use --trust-pr only for reviewed/trusted branches')
	root=Path(a.repo).resolve(); out=Path(a.out).resolve()
	if not (root/'tools/benchmark-suite/Cargo.toml').is_file(): raise ValueError('not a #322 checkout')
	out.mkdir(parents=True,exist_ok=True)
	if any(out.iterdir()): raise ValueError('output already used; choose new --out (native CPU checkpoint resume is not implemented)')
	lock=out/'.running'
	try: fd=os.open(lock,os.O_CREAT|os.O_EXCL|os.O_WRONLY,0o600)
	except FileExistsError: raise RuntimeError('output already locked')
	os.close(fd)
	deadline=time.monotonic()+a.budget
	state={'status':'running','quick':None,'standard':None}
	try:
		atomic_json(out/'ai-summary.json',state)
		with pr_locks(a.cpu_only,root,renderer_lock) as env:
			if env is None:return run_pr_inner(a,root,out,deadline,state)
			return run_pr_inner(a,root,out,deadline,state,env=env)
	except (Exception,KeyboardInterrupt) as e:
		(out/'pr-comment.md').unlink(missing_ok=True)
		state.update(status='incomplete_or_failed',reason=str(e))
		atomic_json(out/'ai-summary.json',state)
		raise
	finally:
		lock.unlink(missing_ok=True)


def run_pr_inner(a,root,out,deadline,state,env=None):
	def run(*args):
		return run_logged(*args) if env is None else run_logged(*args,env=env)
	if a.binary:
		binary=Path(a.binary).resolve(strict=True)
	else:
		target=Path(os.environ.get('CARGO_TARGET_DIR',root/'target'))
		if not target.is_absolute(): target=root/target
		code=run(['cargo','build','--locked','--release','-p','victory-benchmark-suite'],root,out/'build.log',deadline)
		if code: raise RuntimeError(f'build failed; see {out / "build.log"}')
		binary=target/'release'/('victory-bench.exe' if os.name=='nt' else 'victory-bench')
	base=[binary,'--repo-root',root,'--pr',str(a.pr),'--pr-repo',a.pr_repo]
	if a.cpu_only: base+=['--cpu-only']
	if a.base_commit: base+=['--base-commit',a.base_commit]
	if a.suite: base+=['--suite',a.suite]
	if a.no_auto_flags: base+=['--no-auto-flags']
	for flag in a.base_env: base+=['--base-env',flag]
	for flag in a.cand_env: base+=['--cand-env',flag]
	def phase(name,offline):
		folder=out/name;folder.mkdir()
		cmd=base+['--profile',name,'--time-limit',str(max(1,budget_left(deadline)-3)),'--out',folder]
		if offline: cmd+=['--offline']
		code=run(cmd,root,folder/'run.log',deadline)
		path=folder/'results.json'
		if not path.is_file():return code,None
		result=summarize(path,exit_code=code)
		if result['pr']!=a.pr or (a.base_commit and result['base_sha']!=a.base_commit.lower()) or result['base_profile']!=name or result['candidate_profile']!=name:
			# do not leave a successful review artifact for an unexpected result
			result['compatible']=False;result['reason']='requested PR, base or profile differs from result'
			result['verdict']=verdict.pr_verdict(result)
			atomic_json(folder/'ai-summary.json',result);write_review_report(result,folder)
			return code or 3,result
		return code,result
	binary_sha=digest(binary)
	quick_code,quick=phase('quick',a.offline)
	if digest(binary)!=binary_sha: raise RuntimeError('harness binary changed during Quick')
	quick_assessment=assess(quick)
	state.update(status='quick_complete' if quick_code==0 and quick_assessment in ('comparable','documentation_only','no_comparable_workloads') else 'quick_failed',quick_exit_code=quick_code,quick=quick,standard=None,binary_sha256=binary_sha,quick_verdict=quick_assessment)
	atomic_json(out/'ai-summary.json',state)
	if quick_code or quick_assessment in ('invalid','failed_correctness_or_execution'):
		return 1
	if quick_assessment=='no_comparable_workloads':
		state['status']='needs_coverage';atomic_json(out/'ai-summary.json',state);return 5
	if a.quick_only or quick_assessment=='documentation_only':
		state['status']='quick_only';atomic_json(out/'ai-summary.json',state);return 0
	# no performance-based rejection on Quick: GPU improvements may be invisible to CPU
	standard_code,standard=phase('standard',True)
	if digest(binary)!=binary_sha: raise RuntimeError('harness binary changed during Standard')
	if standard and (standard['base_sha'],standard['head_sha']) != (quick['base_sha'],quick['head_sha']):
		raise RuntimeError('PR revision changed between profiles; report is not comparable')
	if standard and standard['host']!=quick['host']:
		raise RuntimeError('host or driver changed between profiles')
	if standard:
		if not same_portable_phase(quick.get('portable_gpu'),standard.get('portable_gpu')):
			raise RuntimeError('portable device, shader, or oracle changed between profiles')
		for key,arm,explicit in (('base_env','base',a.base_env),('candidate_env','candidate',a.cand_env)):
			if comparable_env(standard[key],out/'standard',arm,explicit)!=comparable_env(quick[key],out/'quick',arm,explicit):
				raise RuntimeError('feature switches changed between profiles')
	standard_verdict=assess(standard)
	valid=standard_code==0 and standard_verdict=='comparable'
	state.update(status='complete' if valid else 'standard_failed',standard_exit_code=standard_code,standard=standard,standard_verdict=standard_verdict)
	atomic_json(out/'ai-summary.json',state)
	if valid and standard.get('interleaved') is True and (standard.get('rounds') or 0) >= 8:
		(out/'pr-comment.md').write_text(public_comment(standard),encoding='utf-8')
	print(out/'ai-summary.json')
	return standard_code or (0 if valid else 1)


def presentation_rows(r):
	rows=[]
	for d in r['rows']:
		conf=d.get('confidence') or {};lo,hi=d.get('review_ci95_pct') or [conf.get('ci_low_pct'),conf.get('ci_high_pct')]
		rows.append([d.get('name') or '(unknown)', d.get('execution_kind') or 'unknown', verdict.number(d.get('baseline_median_ms')), verdict.number(d.get('candidate_median_ms')), verdict.percent(d.get('change_pct')), verdict.interval([lo,hi]), d.get('equivalence') or 'unknown', verdict.label(d.get('review_classification') or 'inconclusive') + (' (reported: '+verdict.label(d.get('classification'))+')' if d.get('review_classification')=='inconclusive' else '') + (' — '+d['review_gate'] if d.get('review_gate') else '')])
	return rows


def public_comment(r):
	def clean(v): return verdict.markdown_cell(v if v is not None else '—')
	decision=r.get('verdict') or verdict.pr_verdict(r)
	lines=['## Synthetic benchmark results','',f'**{clean(decision["headline"])}**','',f'Base `{clean(r["base_sha"])}` → candidate `{clean(r["head_sha"])}`.',f'Host: {clean(r["host"].get("os"))} / {clean(r["host"].get("arch"))}; {clean(r["host"].get("cpu_model"))}; GPU: {clean(r["host"].get("gpu_device"))}.','',f'Completed comparison blocks: {len(r["schedule"])//4}; coverage: {clean(r["coverage"].get("status"))}.',f'Counts: {clean(decision["counts"])}.',f'Baseline switches: {clean(r.get("base_env",[]))}; candidate switches: {clean(r.get("candidate_env",[]))}.',f'Driver: {clean(r["host"].get("driver_info"))}; fixed ABBA schedule (possible position bias).','', '| Workload | Scope | Base (ms) | Candidate (ms) | Change | 95% CI | Equivalence | Verdict |','|---|---|---:|---:|---:|---|---|---|']
	lines.extend('| '+' | '.join(map(clean,row))+' |' for row in presentation_rows(r))
	if note:=portable_note(r):lines+=['',clean(note)]
	lines+=['','Negative duration changes are faster. No detected difference is not proof of equivalence. Synthetic benchmark only; no gameplay FPS inference. Review flags, coverage and oracle limits before posting.','']
	return '\n'.join(lines)


def write_review_report(r,folder):
	d=r['verdict']
	meta=[f'Base {r["base_sha"]} → candidate {r["head_sha"]}',f'{r["host"].get("os")} / {r["host"].get("arch")} • {r["host"].get("cpu_model")} • {r["host"].get("gpu_device")}',f'Coverage: {r["coverage"].get("status")} • paired blocks: {len(r["schedule"])//4}',str(d['counts']),f'Baseline switches: {r.get("base_env",[])}; candidate switches: {r.get("candidate_env",[])}',f'Driver: {r["host"].get("driver_info")} • fixed ABBA schedule']
	if note:=portable_note(r):meta.append(note)
	Path(folder,'review.html').write_text(verdict.render_html('PR benchmark review',d['headline'],meta,['Workload','Scope','Base (ms)','Candidate (ms)','Change','95% CI','Equivalence','Verdict'],presentation_rows(r),['Negative duration changes are faster. Structurally valid but semantically unverified results are not confirmed wins.','Synthetic workloads only; no gameplay FPS inference. See the original report.html and results.json for full evidence.']),encoding='utf-8')


def remote(a):
	# remote machine must already have this package, deps and a trusted checkout
	if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*',a.host): raise ValueError('use a configured SSH host alias')
	if not a.remote_repo.startswith('/') or not a.remote_out.startswith('/'): raise ValueError('remote paths must be absolute')
	cmd=['python3',a.remote_repo+'/tools/benchmark-suite/portable-gpu/auto_pr.py','--repo',a.remote_repo,'--out',a.remote_out,'--pr',str(a.pr),'--budget',str(a.budget),'--trust-pr']
	if not a.trust_pr: raise ValueError('explicit --trust-pr required for remote builds')
	if a.base_commit: cmd+=['--base-commit',a.base_commit]
	if a.suite: cmd+=['--suite',a.suite]
	if a.cpu_only: cmd+=['--cpu-only']
	if a.quick_only: cmd+=['--quick-only']
	if a.no_auto_flags: cmd+=['--no-auto-flags']
	for flag in a.base_env: cmd+=['--base-env',flag]
	for flag in a.cand_env: cmd+=['--cand-env',flag]
	cmd+=['--pr-repo',a.pr_repo]
	return subprocess.run(['ssh','-o','BatchMode=yes','-o','ConnectTimeout=10',a.host,shlex.join(cmd)],timeout=a.budget+30,check=False).returncode


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',default=str(HERE.parents[2]));p.add_argument('--pr',type=int);p.add_argument('--pr-repo',default='lobomfz/VIctory-xmem');p.add_argument('--base-commit');p.add_argument('--suite');p.add_argument('--out');p.add_argument('--budget',type=int,default=300);p.add_argument('--binary');p.add_argument('--cpu-only',action='store_true');p.add_argument('--quick-only',action='store_true');p.add_argument('--no-auto-flags',action='store_true');p.add_argument('--offline',action='store_true');p.add_argument('--trust-pr',action='store_true');p.add_argument('--base-env',action='append',default=[]);p.add_argument('--cand-env',action='append',default=[]);p.add_argument('--summarize');p.add_argument('--host');p.add_argument('--remote-repo');p.add_argument('--remote-out');a=p.parse_args()
	try:
		if a.summarize: print(json.dumps(summarize(a.summarize),indent=2));return 0
		if not a.pr or a.pr<1 or a.budget<1: raise ValueError('--pr and positive --budget required')
		if a.host:
			if not a.remote_repo or not a.remote_out or a.offline or a.binary: raise ValueError('remote requires --remote-repo and --remote-out; --offline and --binary unsupported')
			return remote(a)
		if not a.out: raise ValueError('--out required')
		return run_pr(a)
	except (OSError,ValueError,RuntimeError,TimeoutError,subprocess.TimeoutExpired) as e:
		print(f'not completed: {e}',file=sys.stderr);return 1

if __name__=='__main__': sys.exit(main())
