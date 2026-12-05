"""Real subgroup control after applying the optional subgroup execution patch."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import sys
from smoke_evidence import verify_positive, verify_negative
from negative_evidence import verify_rejected_output
from common import atomic_json, deadline, digest, execute, executable, load, new_output, remaining, process


def generate(out,groups,value=17):
	out=Path(out)
	if type(groups) is not int or type(value) is not int or not 1<=groups<=8192 or not 1<=value<=1000:raise ValueError('invalid fixture size or value')
	n=64*groups
	(out/'input.bin').write_bytes(struct.pack('<I',value)*n)
	(out/'zero.bin').write_bytes(bytes(n*4))
	(out/'expected.bin').write_bytes(struct.pack('<I',value+1)*n)
	manifest={'protocol':1,'entry':'main','local_size':[64,1,1],'groups_x':groups,'bindings':[{'binding':0,'type':'storage','input':'input.bin','expected':'input.bin'},{'binding':1,'type':'storage','input':'zero.bin','expected':'expected.bin'}]}
	return manifest


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--runner',required=True);p.add_argument('--out',required=True);p.add_argument('--groups',type=int,default=128);p.add_argument('--mode',choices=('hardware','software','auto'),default='auto');p.add_argument('--budget',type=float,default=120);a=p.parse_args()
	out=new_output(a.out);end=deadline(a.budget);shader=out/'subgroup.spv';package=Path(__file__).resolve().parents[1]
	# Use the actual installed protocol value, not an assumed version.
	sys.path.insert(0,str(package));import bench
	manifest=generate(out,a.groups);manifest['protocol']=bench.PROTOCOL;atomic_json(out/'manifest.json',manifest)
	execute([executable('glslangValidator'),'-V','--target-env','vulkan1.1','-S','comp','-o',shader,Path(__file__).parent/'fixtures/subgroup.comp'],end)
	info=bench.inspect_spirv(shader)
	if info.get('required_subgroup_ops',0)&5!=5:raise ValueError('subgroup arithmetic was not emitted or patch is missing')
	cmd=[sys.executable,package/'bench.py','compare','--base',shader,'--candidate',shader,'--manifest',out/'manifest.json','--runner',a.runner,'--mode',a.mode,'--profile','quick']
	execute(cmd+['--out',out/'positive','--budget',str(remaining(end))],end)
	report=verify_positive(out/'positive',shader,out/'manifest.json',a.mode)
	data=bytearray((out/'expected.bin').read_bytes());data[0]^=1;(out/'wrong.bin').write_bytes(data)
	manifest['bindings'][1]['expected']='wrong.bin';atomic_json(out/'wrong-manifest.json',manifest)
	cmd[cmd.index('--manifest')+1]=out/'wrong-manifest.json'
	code,_=process(cmd+['--out',out/'negative','--budget',str(remaining(end))],end)
	verify_negative(out/'negative',code)
	negative_identity=dict(report['identity'])
	negative_identity['data_sha256']=dict(negative_identity['data_sha256'], **{'1/expected':digest(out/'wrong.bin')})
	verify_rejected_output(out/'negative','1',negative_identity,out/'wrong-manifest.json',(out/'expected.bin').read_bytes(),0)
	atomic_json(out/'subgroup-validation.json',{'status':'passed','scope':'one synthetic subgroup arithmetic control','evidence':report['evidence'],'production_shader_coverage':False})


if __name__=='__main__':main()
