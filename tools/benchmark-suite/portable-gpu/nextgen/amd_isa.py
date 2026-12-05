"""Compile pinned SPIR-V pairs with AMD RGA; compiler-only, never GPU timing."""
import argparse
import csv
import re
import shutil
from pathlib import Path
import sys

from common import atomic_json, deadline, digest, executable, execute, new_output
from spirv import inspect

TARGETS=('gfx1100','gfx1101','gfx1200','gfx1201')
FIELDS={
	'vgprs':{'vgprs','vgprsused','usedvgprs','numusedvgprs','numvgprs'},
	'sgprs':{'sgprs','sgprsused','usedsgprs','numusedsgprs','numsgprs'},
	'lds_bytes':{'ldsbytes','ldsusagebytes','usedldsbytes','ldsusedbytes'},
	'scratch_bytes':{'scratchbytes','scratchmemorybytes','scratchsizebytes'},
	'isa_bytes':{'isabytes','isasizebytes'},
}


def norm(s):return re.sub(r'[^a-z0-9]','',s.casefold())


def parse_analysis(path):
	with Path(path).open(encoding='utf-8-sig',newline='') as f:
		reader=csv.DictReader(f)
		rows=list(reader)
	if not reader.fieldnames or len(rows)!=1 or None in rows[0] or None in rows[0].values() or len(set(map(norm,reader.fieldnames)))!=len(reader.fieldnames):
		raise ValueError('ambiguous RGA statistics table')
	row=rows[0];metrics={}
	for field,aliases in FIELDS.items():
		matches=[v for k,v in row.items() if norm(k) in aliases]
		if len(matches)>1:raise ValueError(f'ambiguous RGA metric {field}')
		if matches:
			s=(matches[0] or '').strip()
			if re.fullmatch(r'[0-9]+',s):metrics[field]=int(s)
	return {'metrics':metrics,'raw':row}


def only_file(folder, suffix):
	found=[p for p in Path(folder).glob('*'+suffix) if p.is_file() and p.stat().st_size>0]
	if len(found)!=1:raise RuntimeError(f'expected exactly one nonempty {suffix} output in {folder}, got {len(found)}')
	return found[0]


def compare(base,candidate,out,rga,validator,targets,version_pin,budget):
	if not targets or len(set(targets))!=len(targets) or any(t not in TARGETS for t in targets):raise ValueError('invalid or duplicate AMD target')
	end=deadline(budget);out=new_output(out)
	state={'status':'running','evidence':'amd_rga_offline_compiler_only','targets':{},'performance_claim':None,'correctness':'not_executed'}
	atomic_json(out/'isa-summary.json',state)
	try:
		rga=executable(rga);validator=executable(validator);rga_sha=digest(rga);validator_sha=digest(validator)
		version=execute([rga,'--version'],end).strip()
		if not re.fullmatch(r'\d+\.\d+(?:\.\d+)?',version_pin) or not re.search(r'(?<![\d.])'+re.escape(version_pin)+r'(?![\d.])',version):raise ValueError('RGA version pin does not match version output')
		help_text=execute([rga,'-s','vk-spv-offline','-h'],end)
		for arg in ('--comp','--asic','--isa','--analysis'):
			if arg not in help_text:raise ValueError(f'pinned RGA lacks {arg}')
		state.update(rga_version=version,rga_sha256=rga_sha,validator_sha256=validator_sha,validator_version=execute([validator,'--version'],end))
		for name,source in [('base',base),('candidate',candidate)]:
			p=out/(name+'.spv');sha=digest(source);shutil.copyfile(source,p)
			info=inspect(p)
			if info['sha256']!=sha:raise ValueError('SPIR-V changed while staging')
			if info['entries']!=[{'stage':'comp','name':'main'}]:raise ValueError('RGA adapter currently supports one main compute entry; graphics/RT pipelines require explicit PSO support')
			execute([validator,'--target-env',info['target_env'],p],end)
			state[name]=info
		for target in targets:
			row={}
			for name in ('base','candidate'):
				folder=out/target/name;folder.mkdir(parents=True)
				p=out/(name+'.spv')
				if digest(p)!=state[name]['sha256'] or digest(rga)!=rga_sha or digest(validator)!=validator_sha:raise ValueError('compiler or input changed')
				cmd=[rga,'-s','vk-spv-offline','--comp',p,'--asic',target,'--isa',folder/'shader.isa','--analysis',folder/'statistics.csv']
				execute(cmd,end,cwd=folder,log=folder/'compiler.log')
				isa=only_file(folder,'.isa');stats=only_file(folder,'.csv')
				parsed=parse_analysis(stats)
				row[name]={'argv':[str(x) for x in cmd],'isa_sha256':digest(isa),'statistics_sha256':digest(stats),**parsed}
				if digest(p)!=state[name]['sha256'] or digest(rga)!=rga_sha or digest(validator)!=validator_sha:raise ValueError('compiler or input changed during compilation')
			b,c=row['base']['metrics'],row['candidate']['metrics'];row['delta']={k:c[k]-b[k] for k in sorted(b.keys()&c.keys())}
			row['status']='compiler_metrics' if row['delta'] else 'compiler_artifacts_only'
			state['targets'][target]=row;atomic_json(out/'isa-summary.json',state)
		state['status']='complete';return state
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'isa-summary.json',state)


def main():
	p=argparse.ArgumentParser(description=__doc__)
	for k in ('base','candidate','out'):p.add_argument('--'+k,required=True,type=Path)
	p.add_argument('--rga',default='rga');p.add_argument('--validator',default='spirv-val');p.add_argument('--rga-version',required=True)
	p.add_argument('--targets',nargs='+',choices=TARGETS,default=['gfx1100','gfx1200','gfx1201']);p.add_argument('--budget',type=float,default=300)
	a=p.parse_args()
	if len(set(a.targets))!=len(a.targets):p.error('duplicate targets')
	compare(a.base,a.candidate,a.out,a.rga,a.validator,a.targets,a.rga_version,a.budget)
	return 0


if __name__=='__main__':sys.exit(main())
