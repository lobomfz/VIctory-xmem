"""Bounded fully populated nonuniform runtime-array control; no guest heap claim."""
import argparse
from pathlib import Path
import struct
import sys
from smoke_evidence import verify_positive, verify_negative
from negative_evidence import verify_rejected_output
from common import atomic_json, deadline, digest, execute, executable, load, new_output, remaining, process


def generate(out,groups):
	out=Path(out)
	if type(groups) is not int or not 1<=groups<=8192:raise ValueError('invalid group count')
	bindings=[];values=[11,29,53,97]
	for i,value in enumerate(values):
		name=f'input-{i}.bin';(out/name).write_bytes(struct.pack('<I',value))
		bindings.append({'binding':0,'element':i,'type':'storage','input':name,'expected':name})
	n=64*groups;(out/'zero.bin').write_bytes(bytes(n*4));(out/'expected.bin').write_bytes(struct.pack(f'<{n}I',*(values[i%4]+i for i in range(n))))
	bindings.append({'binding':1,'type':'storage','input':'zero.bin','expected':'expected.bin'})
	return {'entry':'main','local_size':[64,1,1],'groups_x':groups,'bindings':bindings}


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--runner',required=True);p.add_argument('--out',required=True);p.add_argument('--mode',choices=('hardware','software','auto'),default='auto');p.add_argument('--groups',type=int,default=128);p.add_argument('--budget',type=float,default=120);a=p.parse_args()
	out=new_output(a.out);end=deadline(a.budget);shader=out/'bindless.spv';package=Path(__file__).resolve().parents[1]
	sys.path.insert(0,str(package));import bench
	m=generate(out,a.groups);m['protocol']=bench.PROTOCOL;atomic_json(out/'manifest.json',m)
	execute([executable('glslangValidator'),'-V','--target-env','vulkan1.2','-S','comp','-o',shader,Path(__file__).parent/'fixtures/bindless.comp'],end)
	info=bench.inspect_spirv(shader)
	if info.get('required_descriptor_ops',0)&20!=20 or info.get('descriptor_arrays')!={'0':None}:raise ValueError('runtime nonuniform storage array not emitted or patch missing')
	cmd=[sys.executable,package/'bench.py','compare','--base',shader,'--candidate',shader,'--manifest',out/'manifest.json','--runner',a.runner,'--mode',a.mode,'--profile','quick']
	execute(cmd+['--out',out/'positive','--budget',str(remaining(end))],end)
	r=verify_positive(out/'positive',shader,out/'manifest.json',a.mode)
	wrong=bytearray((out/'expected.bin').read_bytes());wrong[0]^=1;(out/'wrong.bin').write_bytes(wrong)
	m['bindings'][-1]['expected']='wrong.bin';atomic_json(out/'wrong-manifest.json',m)
	cmd[cmd.index('--manifest')+1]=out/'wrong-manifest.json'
	code,_=process(cmd+['--out',out/'negative','--budget',str(remaining(end))],end)
	verify_negative(out/'negative',code)
	negative_identity=dict(r['identity'])
	negative_identity['data_sha256']=dict(negative_identity['data_sha256'], **{'1/expected':digest(out/'wrong.bin')})
	verify_rejected_output(out/'negative','1',negative_identity,out/'wrong-manifest.json',(out/'expected.bin').read_bytes(),0)
	atomic_json(out/'bindless-validation.json',{'status':'passed','scope':'one fully populated synthetic storage-buffer descriptor array','evidence':r['evidence'],'production_shader_coverage':False})


if __name__=='__main__':main()
