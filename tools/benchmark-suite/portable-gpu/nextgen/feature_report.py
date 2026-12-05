"""Inventory feature support reported by the real patched Vulkan runner.
Reported capabilities are not an execution or performance verdict.
"""
import argparse
import json
from common import deadline, executable, execute_json


def classify(device):
	ops=device.get('subgroup_operations',0);stages=device.get('subgroup_stages',0)
	descriptor=device.get('descriptor_features',0);advanced=device.get('advanced_feature_flags',0)
	for value in (ops,stages,descriptor,advanced):
		if type(value) is not int or value<0:raise ValueError('invalid capability bitmask')
	return {'device':device.get('device'),'index':device['index'],'device_type':device['device_type'],'software':device['software'],
		'compute_subgroup_arithmetic':bool(stages&32 and ops&5==5),
		'bounded_nonuniform_storage_array':descriptor&20==20,
		'mesh_reported':bool(advanced&1),'task_reported':bool(advanced&2),'ray_query_as_bda_reported':bool(advanced&4),
		'advanced_probe_present':'advanced_feature_flags' in device,'scope':'advertised capabilities; not pipeline creation or execution'}


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--runner',required=True);a=p.parse_args()
	r=execute_json([executable(a.runner),'probe'],deadline(20))
	print(json.dumps({'status':'capability_inventory','devices':[classify(d) for d in r['devices']]},indent=2))


if __name__=='__main__':main()
