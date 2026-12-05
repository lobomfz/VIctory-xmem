"""Convert all pinned production mesh exports using the project's exact converter.
Static evidence only; Vulkan pipeline layout/graphics execution remains separate.
"""
import argparse
from pathlib import Path
import shutil
from common import atomic_json, deadline, digest, execute, executable, load, new_output
from mesh_export import SOURCE_BLOBS
from setup_tools import CONVERTER_REV, cache_session
from spirv import inspect


def compile_mesh(source,out,converter,validator,budget):
	source=Path(source).resolve(strict=True);m=load(source/'mesh-export.json');out=new_output(out);end=deadline(budget)
	revision=m.get('revision')
	state={'status':'running','revision':revision,'converter_revision':CONVERTER_REV,'evidence':'production_mesh_static_conversion_only','correctness':'not_executed','performance_claim':None,'modules':{}}
	atomic_json(out/'mesh-spirv.json',state)
	try:
		files=[f'{case}-mode{mode}.dxil' for case in ('triangle','edge','culled') for mode in range(4)]+['constant-color.dxil']
		if m.get('status')!='complete' or not isinstance(revision,str) or revision not in SOURCE_BLOBS or set(m['sha256'])!=set(files):raise ValueError('missing pinned complete mesh export')
		converter=executable(converter);validator=executable(validator);csha=digest(converter);vsha=digest(validator)
		state.update(converter_sha256=csha,validator_sha256=vsha)
		for name in files:
			dxil=out/name;shutil.copyfile(source/name,dxil)
			if digest(dxil)!=m['sha256'][name]:raise ValueError('mesh DXIL changed')
			spv=dxil.with_suffix('.spv');cmd=[converter,dxil,'--output',spv,'--validate','--ssbo-uav','--ssbo-srv','--no-bda']
			execute(cmd,end,log=out/(name+'.convert.log'))
			info=inspect(spv);stage='frag' if name=='constant-color.dxil' else 'mesh'
			if len(info['entries'])!=1 or info['entries'][0]['stage']!=stage:raise ValueError(f'expected {stage} entry: {name}')
			execute([validator,'--target-env',info['target_env'],spv],end,log=out/(name+'.validate.log'))
			if digest(spv)!=info['sha256'] or digest(dxil)!=m['sha256'][name] or digest(converter)!=csha or digest(validator)!=vsha:raise ValueError('staged module or compiler changed')
			state['modules'][name]=info;atomic_json(out/'mesh-spirv.json',state)
		state['status']='complete';return state
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'mesh-spirv.json',state)


def main():
	p=argparse.ArgumentParser(description=__doc__)
	for k in ('source','out','tools'):p.add_argument('--'+k,required=True)
	p.add_argument('--budget',type=float,default=300);a=p.parse_args()
	# Only invalidate a report created by this invocation, never an existing result.
	output=Path(a.out)
	if output.exists():raise FileExistsError(output)
	completed=False
	try:
		with cache_session(a.tools) as (tools,_):
			compile_mesh(a.source,a.out,tools['converter'],tools['validator'],a.budget)
			completed=True
	except Exception as exc:
		report=output/'mesh-spirv.json'
		if completed and report.is_file():
			state=load(report);state.update(status='failed',reason=str(exc));atomic_json(report,state)
		raise


if __name__=='__main__':main()
