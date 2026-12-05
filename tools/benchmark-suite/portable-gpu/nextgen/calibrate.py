"""Calibrate with independent controls; never use PR timing to select a profile."""
import argparse
import math
import re
import statistics
import struct
import random
from pathlib import Path
import sys

from common import atomic_json, deadline, digest, execute, load, new_output, remaining
from negative_evidence import verify_rejected_output


CONTROL_SHA256 = {'affine.spv': '965176c5db51d4963368d4b5403c7d426eb1d2e0e77bd2f1c886d4c64d6452f7', 'wrong.spv': 'ae070975a1efd6ca4ca3146461ead3140326cfc71979d4b05cf115928a2b7e60', 'slow.spv': 'ac17d091343f8a79c63f6e99a84eebaa04d994436e839cf2ca6f4b0f62d12f79'}

def validate_control_inputs(folder, groups=None):
	# Pin the exact #10 control instruction streams; do not trust report labels.
	manifest=load(folder/'fixture.json')
	n=manifest.get('groups_x')
	if type(n) is not int or not 1<=n<=8192 or (groups is not None and n!=groups):raise ValueError('unexpected calibration group count')
	if manifest.get('protocol')!=1 or manifest.get('entry')!='main' or manifest.get('local_size')!=[64,1,1] or manifest.get('bindings')!=[{'binding':0,'type':'storage','input':'input.bin','expected':'expected.bin'}]:raise ValueError('unexpected control manifest')
	for name,expected in CONTROL_SHA256.items():
		if digest(folder/name)!=expected:raise ValueError('control shader bytes differ from pinned #10 control')
	rng=random.Random(322);values=[rng.getrandbits(32) for _ in range(n*64)]
	initial=struct.pack(f'<{len(values)}I',*values)
	expected=struct.pack(f'<{len(values)}I',*((v*1664525+1013904223)&0xffffffff for v in values))
	if (folder/'input.bin').read_bytes()!=initial or (folder/'expected.bin').read_bytes()!=expected:raise ValueError('control input or independent CPU oracle differs')
	return digest(folder/'fixture.json'),{'0/input':digest(folder/'input.bin'),'0/expected':digest(folder/'expected.bin')}


def raw_stats(report):
	"""Independently verify the four Standard blocks and exact oracle evidence."""
	i=report['identity'];blocks=report.get('blocks');device=i['device']
	if report.get('schedule')!=['ABBA','BAAB','ABBA','BAAB'] or not isinstance(blocks,list) or len(blocks)!=4 or i.get('blocks')!=4 or i.get('samples')!=15 or i.get('warmup')!=4 or i.get('profile')!='standard':
		raise ValueError('incomplete Standard schedule')
	oracle={k.rsplit('/',1)[0]:v for k,v in i['data_sha256'].items() if k.endswith('/expected')}
	if not oracle:raise ValueError('missing independent expected output hashes')
	if device.get('software') is not False or device.get('device_type') not in (1,2) or type(device.get('timestamp_bits')) is not int or not 1<=device['timestamp_bits']<=64:
		return None
	period=device.get('timestamp_period_ns');resolution=period/1e6 if type(period) in (int,float) and math.isfinite(period) and period>0 else 0
	if not resolution:raise ValueError('missing timestamp period')
	ratios=[];drifts=[[],[]];minimum=float('inf');placements=set()
	for n,block in enumerate(blocks):
		order=(0,1,1,0) if n%2==0 else (1,0,0,1)
		if not isinstance(block,list) or len(block)!=4:raise ValueError('incomplete paired block')
		values=[]
		for side,arm in zip(order,block):
			if arm.get('shader_sha256')!=i[('base','candidate')[side]]['sha256'] or arm.get('device_info')!=device or arm.get('output_sha256')!=oracle or arm.get('correctness')!='exact_bytes':
				raise ValueError('arm identity or exact output mismatch')
			samples=arm.get('timestamp_ms');wall=arm.get('submit_wall_ms')
			if not isinstance(samples,list) or not isinstance(wall,list) or len(samples)!=15 or len(wall)!=15 or any(type(v) not in (int,float) or not math.isfinite(v) or v<=0 for v in samples+wall):
				raise ValueError('invalid raw samples')
			if any(t>w+max(.1,.1*w) for t,w in zip(samples,wall)):raise ValueError('inconsistent device clock')
			if device['timestamp_bits']<64 and max(wall)>=2**device['timestamp_bits']*resolution: return None
			flags=arm.get('buffer_memory_flags')
			if not isinstance(flags,list) or len(flags)!=1 or any(type(v) is not int or v<0 or not v&2 for v in flags):raise ValueError('invalid control memory placement')
			values.append(statistics.median(samples));placements.add(tuple(flags))
		minimum=min(minimum,*values)
		logs=list(map(math.log,values));indices=[[j for j,x in enumerate(order) if x==s] for s in (0,1)]
		ratios.append((sum(logs[j] for j in indices[1])-sum(logs[j] for j in indices[0]))/2)
		for side,(a,b) in enumerate(indices):drifts[side].append(100*(values[b]/values[a]-1))
	if minimum<=20*resolution or len(placements)!=1 or not next(iter(placements)):
		return None
	mean=statistics.mean(ratios);se=statistics.stdev(ratios)/2
	margin=2*max(-math.log1p(-resolution/minimum),math.log1p(resolution/minimum))
	pct=lambda x:100*math.expm1(x)
	return {'paired_change_pct':pct(mean),'ci95_pct':[pct(mean-3.182*se-margin),pct(mean+3.182*se+margin)],
		'median_abs_baseline_drift_pct':statistics.median(map(abs,drifts[0])),
		'median_abs_candidate_drift_pct':statistics.median(map(abs,drifts[1])),
		'max_abs_arm_drift_pct':max(map(abs,drifts[0]+drifts[1]))}


def same_stats(raw,reported):
	if raw is None:return False
	for k,v in raw.items():
		w=reported.get(k)
		if isinstance(v,list):
			if not isinstance(w,list) or len(w)!=len(v):return False
			pairs=zip(v,w)
		else:pairs=[(v,w)]
		if not all(type(y) in (int,float) and math.isfinite(y) and math.isclose(x,y,rel_tol=1e-8,abs_tol=1e-8) for x,y in pairs):return False
	return True


def verify_artifacts(report, folder):
	root=Path(folder).resolve();seen=set()
	for block in report['blocks']:
		for arm in block:
			rel=Path(arm['artifact_dir'])
			if rel.is_absolute() or '..' in rel.parts:raise ValueError('unsafe arm artifact path')
			path=(root/rel).resolve(strict=True)
			if any(p.is_symlink() for p in (root/rel,*(root/rel).parents) if root in p.parents) or root not in path.parents or path in seen:raise ValueError('duplicate or escaping arm artifact directory')
			seen.add(path)
			if (path/'result.json').is_symlink() or load(path/'result.json')!=arm:raise ValueError('raw arm artifact disagrees with report')
			for key,expected in arm['output_sha256'].items():
				if not re.fullmatch(r'(?:1-)?[0-9]+(?:_e[0-9]+)?',key):raise ValueError('unsafe output binding key')
				output=path/(key+'.bin')
				if output.is_symlink() or digest(output)!=expected:raise ValueError('output artifact hash mismatch')


def evaluate(folder, groups=None):
	folder=Path(folder)
	fixture_sha,oracle_hashes=validate_control_inputs(folder,groups)
	control=load(folder/'selftest.json')
	if control.get('status')!='complete' or control.get('positive') is not True or control.get('negative_rejected') is not True:
		raise ValueError('positive and negative controls must both pass')
	results={name:load(folder/name/'results.json') for name in ('aa','added_work','removed_work')}
	device=results['aa']['identity']['device']
	identity=results['aa']['identity']
	if identity.get('fixture_sha256')!=fixture_sha or identity.get('data_sha256')!=oracle_hashes:raise ValueError('control report is not bound to independent inputs')
	for k in ('runner_sha256','orchestrator_sha256','reporter_sha256','controls_sha256'):
		if not isinstance(identity.get(k),str) or not re.fullmatch('[a-f0-9]{64}',identity[k]):raise ValueError('missing control tool identity: '+k)
	negative_identity=dict(identity,candidate={'sha256':CONTROL_SHA256['wrong.spv']})
	values=struct.iter_unpack('<I',(folder/'input.bin').read_bytes())
	wrong=b''.join(struct.pack('<I',(v*1664525+1013904224)&0xffffffff) for v, in values)
	verify_rejected_output(folder/'negative','0',negative_identity,folder/'fixture.json',wrong,1)
	checks=[]
	# Ensure the known heavier module is the same in both sensitivity directions.
	aa,added,removed=(results[n]['identity'] for n in ('aa','added_work','removed_work'))
	if not (aa['base']['sha256']==aa['candidate']['sha256']==added['base']['sha256']==removed['candidate']['sha256'] and added['candidate']['sha256']==removed['base']['sha256']==CONTROL_SHA256['slow.spv'] and aa['base']['sha256']==CONTROL_SHA256['affine.spv']):
		raise ValueError('control shader pair differs')
	for name, expected in [('aa',None),('added_work','regressed'),('removed_work','improved')]:
		r=results[name];t=r['timestamp_comparison'];i=r['identity']
		if any(i.get(k)!=identity.get(k) for k in ('device','runner_sha256','orchestrator_sha256','reporter_sha256','controls_sha256','host','machine','validator_sha256','icd_environment','fixture_sha256','data_sha256')):
			raise ValueError('control device, tool or environment changed')
		if r.get('correctness')!='exact_bytes_against_manifest_oracle' or r.get('completed_blocks')!=4 or r.get('resumed_session'):
			raise ValueError('control evidence is not a fresh complete comparison')
		ci=t.get('ci95_pct');lo,hi=ci if isinstance(ci,list) and len(ci)==2 else (None,None);delta=t.get('paired_change_pct')
		finite=all(type(x) in (int,float) and math.isfinite(x) for x in (lo,hi,delta))
		if name=='aa':
			# Demand actual precision (equivalence band), not just lack of significance.
			passed=finite and -2<=lo<=delta<=hi<=2 and r.get('identical_spirv') is True and t.get('calibration_classification')=='equivalent_within_threshold'
		else:
			passed=finite and lo<=delta<=hi and ((lo>2) if expected=='regressed' else (hi< -2)) and t.get('classification')==expected and r.get('identical_spirv') is False
		passed=passed and r.get('evidence')=='native_device_execution' and 'timestamp_quality' in r and r['timestamp_quality'] is None and same_stats(raw_stats(r),t)
		if passed:verify_artifacts(r,folder/name)
		for k,limit in [('median_abs_baseline_drift_pct',5),('median_abs_candidate_drift_pct',5),('max_abs_arm_drift_pct',15)]:
			v=t.get(k);passed=passed and type(v) in (int,float) and math.isfinite(v) and 0<=v<=limit
		checks.append({'control':name,'pass':bool(passed),'classification':t.get('classification'),'ci95_pct':[lo,hi],'delta_pct':delta})
	return {'pass':all(c['pass'] for c in checks),'device':device,'identity':{k:identity.get(k) for k in ('runner_sha256','orchestrator_sha256','reporter_sha256','controls_sha256','validator_sha256','icd_environment','host','machine')},'checks':checks,'reports':{n:digest(folder/n/'results.json') for n in results}}


def calibrate(bench, runner, out, sizes, budget, mode='hardware'):
	if mode!='hardware' or not 1<=len(sizes)<=8 or any(type(g) is not int or not 1<=g<=8192 for g in sizes) or sorted(set(sizes))!=list(sizes):raise ValueError('calibration requires hardware and increasing unique group counts 1..8192')
	end=deadline(budget);out=new_output(out)
	state={'status':'running','trials':[],'selected_groups':None,'scope':'backend control sensitivity only; not a production workload timing verdict'}
	atomic_json(out/'calibration.json',state)
	try:
		for groups in sizes:
			folder=out/f'groups-{groups}'
			cmd=[sys.executable,bench,'selftest','--runner',runner,'--mode',mode,'--profile','standard','--groups',str(groups),'--sensitivity']
			execute(cmd+['--out',folder,'--budget',str(remaining(end))],end,log=out/f'{groups}.log')
			trial=evaluate(folder,groups);trial['groups']=groups
			state['trials'].append(trial);atomic_json(out/'calibration.json',state)
			if not trial['pass']:continue
			confirm=out/f'confirm-{groups}'
			execute(cmd+['--out',confirm,'--budget',str(remaining(end))],end,log=out/f'confirm-{groups}.log')
			second=evaluate(confirm,groups);second['groups']=groups;second['confirmation']=True
			state['trials'].append(second)
			if second['pass'] and trial['device']==second['device'] and trial['identity']==second['identity']:
				state.update(status='calibrated',selected_groups=groups);break
		else:state['status']='inconclusive'
		return state
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'calibration.json',state)


def main():
	p=argparse.ArgumentParser(description=__doc__)
	p.add_argument('--runner',required=True,type=Path);p.add_argument('--out',required=True,type=Path)
	p.add_argument('--bench',type=Path,default=Path(__file__).resolve().parents[1]/'bench.py')
	p.add_argument('--groups',type=int,nargs='+',default=[64,256,1024,4096]);p.add_argument('--budget',type=float,default=600)
	p.add_argument('--mode',choices=('hardware','software'),default='hardware')
	a=p.parse_args()
	if not 1<=len(a.groups)<=8 or any(not 1<=g<=8192 for g in a.groups) or sorted(set(a.groups))!=a.groups: p.error('supply increasing unique group counts 1..8192')
	if a.mode=='software':p.error('software renderer cannot establish hardware calibration')
	r=calibrate(a.bench.resolve(strict=True),a.runner.resolve(strict=True),a.out,a.groups,a.budget,a.mode)
	print(r['status']);return 0 if r['status']=='calibrated' else 5


if __name__=='__main__':sys.exit(main())
