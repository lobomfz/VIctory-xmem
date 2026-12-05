"""Independent oracles and precise resource contracts for the future native advanced executor.
This generates test data only; it never reports GPU execution or timing.
"""
import argparse
from pathlib import Path
import struct
from common import atomic_json, digest, new_output


def generate(out,groups=64):
	if type(groups) is not int or not 1<=groups<=8192:raise ValueError('invalid group count')
	out=new_output(out);fixtures=Path(__file__).parent/'fixtures'
	(out/'mesh-visible.bin').write_bytes(struct.pack('<4f',1,.5,.25,1)*256)
	(out/'mesh-culled.bin').write_bytes(bytes(16*256))
	(out/'triangle-vertices.bin').write_bytes(struct.pack('<9f',-1,-1,0,1,-1,0,0,1,0))
	(out/'ray-expected.bin').write_bytes(struct.pack('<2I',1,0)*(groups*32))
	(out/'ray-zero.bin').write_bytes(bytes(groups*64*4))
	contract={'status':'fixtures_generated_not_executed','mesh':{'format':'VK_FORMAT_R32G32B32A32_SFLOAT','extent':[16,16],'samples':1,'clear':[0,0,0,0],'cull_mode':'none','depth_test':False,'blend':False,'mesh_groups':1,'variants':{'padded':{'PADDED':1,'CULLED':0},'tight':{'PADDED':0,'CULLED':0},'culled_padded':{'PADDED':1,'CULLED':1},'culled_tight':{'PADDED':0,'CULLED':1}},'expected_visible':'mesh-visible.bin','expected_culled':'mesh-culled.bin'},'ray_query':{'triangle_vertices':'triangle-vertices.bin','vertex_format':'VK_FORMAT_R32G32B32_SFLOAT','vertex_stride':12,'primitive_count':1,'geometry_flags':['OPAQUE'],'tlas_instances':1,'transform':[1,0,0,0,0,1,0,0,0,0,1,0],'mask':255,'disable_triangle_facing_cull':True,'groups_x':groups,'local_size':[64,1,1],'output_initial':'ray-zero.bin','output_expected':'ray-expected.bin'},'shader_sha256':{name:digest(fixtures/name) for name in ('mesh.mesh','mesh.frag','rayquery.comp')},'artifact_sha256':{p.name:digest(p) for p in out.iterdir()},'coverage':'synthetic controls only; no native mesh or HWRT executor included'}
	atomic_json(out/'advanced-contract.json',contract);return contract


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--out',required=True);p.add_argument('--groups',type=int,default=64);a=p.parse_args();generate(a.out,a.groups)


if __name__=='__main__':main()
