"""Validate paired production exports and convert to broad SPIR-V static evidence.
The old compute runner deliberately rejects advanced interfaces; this does not relax it.
"""
import argparse
from pathlib import Path
import sys
import shutil

from common import atomic_json, deadline, digest, executable, execute, load, new_output
from spirv import inspect
from setup_tools import CONVERTER_REV, cache_session, scoped_tool_path


def compile_pair(base_dir,candidate_dir,base_revision,head_revision,fixture,converter,validator,out,budget):
	sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
	from production_pair import read_export, match_exports, verify_blake3
	out=new_output(out);end=deadline(budget)
	state={'status':'running','fixture':fixture,'evidence':'production_translation_static_only','correctness':'not_executed','performance_claim':None,'converter_revision':CONVERTER_REV,'arms':{}}
	atomic_json(out/'static-summary.json',state)
	try:
		converter=executable(converter);validator=executable(validator);csha=digest(converter);vsha=digest(validator)
		base=read_export(base_dir,fixture,base_revision,verify_digest=True,deadline=end)
		candidate=read_export(candidate_dir,fixture,head_revision,verify_digest=True,deadline=end)
		match_exports(base,candidate)
		state.update(converter_sha256=csha,validator_sha256=vsha,guest_sha256=base['guest_sha256'],seed=base['seed'])
		for name,arm in [('base',base),('candidate',candidate)]:
			dxil=out/(name+'.dxil');spv=out/(name+'.spv');shutil.copyfile(arm['dxil'],dxil)
			if digest(dxil)!=arm['dxil_sha256']:raise ValueError('DXIL changed during staging')
			verify_blake3(dxil,arm['recorded_dxil_blake3'],end)
			cmd=[converter,dxil,'--output',spv,'--validate','--ssbo-uav','--ssbo-srv','--no-bda']
			execute(cmd,end,log=out/(name+'.converter.log'))
			info=inspect(spv)
			execute([validator,'--target-env',info['target_env'],spv],end,log=out/(name+'.validator.log'))
			if digest(dxil)!=arm['dxil_sha256'] or digest(spv)!=info['sha256'] or digest(converter)!=csha or digest(validator)!=vsha:raise ValueError('input or tool changed')
			state['arms'][name]={'export':{k:v for k,v in arm.items() if k not in ('guest','dxil')},'spirv':info,'argv':[str(x) for x in cmd]}
		b,c=(state['arms'][x]['spirv'] for x in ('base','candidate'))
		if b['entries']!=c['entries']:raise ValueError('entry interfaces changed; not a comparable static pair')
		state.update(status='complete',identical_spirv=b['sha256']==c['sha256'],instruction_delta=c['instruction_count']-b['instruction_count'])
		return state
	except Exception as exc:
		state.update(status='failed',reason=str(exc));raise
	finally:atomic_json(out/'static-summary.json',state)


def main():
	p=argparse.ArgumentParser(description=__doc__)
	for k in ('base-dir','candidate-dir','base-revision','head-revision','fixture','tools','out'):p.add_argument('--'+k,required=True)
	p.add_argument('--budget',type=float,default=120);a=p.parse_args()
	# Only invalidate a report created by this invocation, never an existing result.
	output=Path(a.out)
	if output.exists():raise FileExistsError(output)
	completed=False
	try:
		with cache_session(a.tools) as (tools,env), scoped_tool_path(env):
			compile_pair(a.base_dir,a.candidate_dir,a.base_revision,a.head_revision,a.fixture,tools['converter'],tools['validator'],a.out,a.budget)
			completed=True
	except Exception as exc:
		report=output/'static-summary.json'
		if completed and report.is_file():
			state=load(report);state.update(status='failed',reason=str(exc));atomic_json(report,state)
		raise


if __name__=='__main__':main()
