import json
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from types import SimpleNamespace

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
import bench
import auto_pr


class PortableTests(unittest.TestCase):
	def test_device_select(self):
		devices=[{'index':0,'queue_family':0,'software':True,'device_type':4,'timestamp_bits':64}, {'index':1,'queue_family':0,'software':False,'device_type':1,'timestamp_bits':64}]
		self.assertEqual(bench.choose_device(devices,'auto')['index'],1)
		self.assertEqual(bench.choose_device(devices,'software')['index'],0)
		self.assertEqual(bench.choose_device(devices,'hardware')['index'],1)
		with self.assertRaises(RuntimeError): bench.choose_device(devices,'hardware',0)
		devices[0]['api_version'] = 0x403000
		self.assertEqual(bench.choose_device(devices, 'auto', min_api=0x403000)['index'], 0)
		with self.assertRaises(RuntimeError):
			bench.choose_device(devices, 'hardware', min_api=0x403000)

	def test_statistics(self):
		block=[{'timestamp_ms':[x]} for x in (100,70,70,100)]
		self.assertEqual(bench.paired_summary([block],'timestamp_ms')['classification'],'descriptive')
		r=bench.paired_summary([block]*4,'timestamp_ms')
		self.assertAlmostEqual(r['paired_change_pct'],-30)
		self.assertEqual(r['classification'],'improved')
		self.assertEqual(bench.paired_summary([[{'timestamp_ms':[]}]*4],'timestamp_ms')['classification'],'unavailable')
		self.assertEqual(bench.paired_summary([[{'timestamp_ms':[1]}]*4]*4,'timestamp_ms')['classification'],'equivalent_within_threshold')

	def test_manifest_positive_oracle(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d); (p/'i').write_bytes(b'1234');(p/'o').write_bytes(b'4321')
			manifest={'protocol':1,'groups_x':1,'local_size':[1,1,1],'bindings':[{'binding':0,'type':'storage','input':'i','expected':'o'}]}
			bench.atomic_json(p/'m.json',manifest)
			_,files=bench.validate_manifest(p/'m.json');self.assertNotEqual(files['0/input'],files['0/expected'])
			(p/'o').write_bytes(b'1234')
			with self.assertRaisesRegex(ValueError,'positive write oracle'): bench.validate_manifest(p/'m.json')

	def test_inspector(self):
		# instruction stream for parser unit test only, not a valid executable shader
		words=[0x07230203,0x00010300,0,20,0]
		def op(n,*args): words.extend([((len(args)+1)<<16)|n,*args])
		op(17,1);op(15,5,1,0x6e69616d,0);op(16,1,17,64,1,1);op(71,5,34,0);op(71,5,33,0);op(71,3,2);op(32,4,12,3);op(59,4,5,12)
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'parser.spv';p.write_bytes(struct.pack(f'<{len(words)}I',*words));r=bench.inspect_spirv(p)
			self.assertEqual(r['bindings'],{'0':'storage'});self.assertEqual(r['entry'],'main');self.assertEqual(r['local_size'],[64,1,1])
			words.append(0);p.write_bytes(struct.pack(f'<{len(words)}I',*words))
			with self.assertRaisesRegex(ValueError,'instruction length'): bench.inspect_spirv(p)

	def test_vulkan13_preserves_binding_numbers_across_sets(self):
		words = [0x07230203, 0x00010600, 0, 20, 0]
		def op(n, *args):
			words.extend([((len(args) + 1) << 16) | n, *args])
		op(17, 1); op(17, 5345); op(15, 5, 1, 0x6e69616d, 0); op(16, 1, 17, 32, 1, 1)
		op(71, 3, 2); op(32, 4, 12, 3)
		for var, set_index in [(5, 0), (6, 1)]:
			op(71, var, 34, set_index); op(71, var, 33, 0); op(59, 4, var, 12)
		with tempfile.TemporaryDirectory() as d:
			path = Path(d) / 'parser.spv'
			path.write_bytes(struct.pack(f'<{len(words)}I', *words))
			info = bench.inspect_spirv(path)
			self.assertEqual(info['target_env'], 'vulkan1.3')
			self.assertEqual(info['bindings'], {'0': 'storage', '1-0': 'storage'})
			op(17, 5346)  # VulkanMemoryModelDeviceScope stays outside the runner contract.
			path.write_bytes(struct.pack(f'<{len(words)}I', *words))
			with self.assertRaisesRegex(ValueError, 'advanced SPIR-V capabilities'):
				bench.inspect_spirv(path)

	def test_storage_array_descriptor_aliases(self):
		def module(second='matching'):
			words=[0x07230203,0x00010500,0,40,0]
			def op(n,*args): words.extend([((len(args)+1)<<16)|n,*args])
			op(17,1);op(17,5302);op(15,5,1,0x6e69616d,0);op(16,1,17,32,1,1)
			op(71,3,2);op(29,6,3);op(32,7,12,6)
			op(71,8,34,0);op(71,8,33,0);op(59,7,8,12)
			op(71,9,34,0);op(71,9,33,0)
			if second=='matching':
				op(59,7,9,12)
			elif second=='scalar':
				op(32,10,12,3);op(59,10,9,12)
			elif second=='uniform':
				op(32,10,2,6);op(59,10,9,2)
			else:
				op(43,11,12,2);op(28,13,3,12);op(32,14,12,13);op(59,14,9,12)
			return struct.pack(f'<{len(words)}I',*words)
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'parser.spv';p.write_bytes(module())
			info=bench.inspect_spirv(p)
			self.assertEqual(info['bindings'],{'0':'storage'})
			self.assertEqual(info['descriptor_arrays'],{'0':None})
			self.assertEqual(info['descriptor_aliases'],{'0':2})
			for invalid in ('scalar','uniform','fixed'):
				p.write_bytes(module(invalid))
				with self.subTest(invalid=invalid),self.assertRaisesRegex(ValueError,'incompatible duplicate shader binding'):
					bench.inspect_spirv(p)

	def test_scalar_storage_descriptor_aliases(self):
		def module(second_storage=12):
			words=[0x07230203,0x00010500,0,40,0]
			def op(n,*args): words.extend([((len(args)+1)<<16)|n,*args])
			op(17,1);op(15,5,1,0x6e69616d,0);op(16,1,17,32,1,1)
			op(71,3,2);op(71,4,2);op(32,7,12,3);op(32,8,second_storage,4)
			for var,ptr,storage in ((9,7,12),(10,8,second_storage)):
				op(71,var,34,1);op(71,var,33,254);op(59,ptr,var,storage)
			return struct.pack(f'<{len(words)}I',*words)
		with tempfile.TemporaryDirectory() as d:
			p=Path(d)/'parser.spv';p.write_bytes(module())
			info=bench.inspect_spirv(p)
			self.assertEqual(info['bindings'],{'1-254':'storage'})
			self.assertEqual(info['descriptor_arrays'],{})
			self.assertEqual(info['descriptor_aliases'],{'1-254':2})
			p.write_bytes(module(2))
			with self.assertRaisesRegex(ValueError,'incompatible duplicate shader binding'):
				bench.inspect_spirv(p)

	def test_oracle_mismatch(self):
		with tempfile.TemporaryDirectory() as d:
			p=Path(d); (p/'i').write_bytes(b'1234');(p/'o').write_bytes(b'4321')
			m={'groups_x':1,'bindings':[{'binding':0,'type':'storage','input':str(p/'i'),'expected':str(p/'o')}]}
			device={'index':0,'timestamp_bits':64};a=SimpleNamespace(samples=1,warmup=0,arm_timeout=1)
			def fake(cmd,timeout):
				(Path(cmd[8])/'0.bin').write_bytes(b'wrong')
				return json.dumps({'device_info':device,'timestamp_ms':[1],'submit_wall_ms':[2]})
			with patch.object(bench,'execute',fake):
				with self.assertRaisesRegex(ValueError,'correctness failure'): bench.run_arm('fake','s',m,device,a,p/'arm',float('inf'))

	def test_compact(self):
		r=auto_pr.compact({'compatible':True,'rounds':4,'pr_info':{'number':322,'base_sha':'a','head_sha':'b'},'deltas':[{'name':'shaders/foo','change_pct':-3,'classification':'improved'}]})
		self.assertEqual(r['head_sha'],'b');self.assertIsNone(r['gameplay_fps']);self.assertIn('shaders/foo',auto_pr.public_comment(r))

if __name__=='__main__': unittest.main()
