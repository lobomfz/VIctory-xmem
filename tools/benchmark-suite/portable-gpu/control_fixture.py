"""Small original SPIR-V control shader; never represents production DXIL."""
import random
import struct
from pathlib import Path

MULTIPLIER = 1664525
INCREMENT = 1013904223
LOCAL_SIZE = 64
SLOW_ROUNDS = 64


def affine_spirv(increment=INCREMENT, extra_rounds=0):
	if not 0<=extra_rounds<=SLOW_ROUNDS: raise ValueError('invalid control work count')
	# SPIR-V 1.3, Vulkan 1.1, a single storage buffer and no optional features
	words = [0x07230203, 0x00010300, 0, 28+extra_rounds, 0]
	def op(code, *args):
		words.extend([((len(args)+1)<<16)|code, *args])
	op(17, 1) # Shader
	op(14, 0, 1) # Logical, GLSL450
	op(15, 5, 20, 0x6e69616d, 0, 10) # GLCompute main, invocation ID input
	op(16, 20, 17, LOCAL_SIZE, 1, 1)
	op(71, 10, 11, 28) # GlobalInvocationId
	op(71, 5, 6, 4) # ArrayStride
	op(71, 6, 2) # Block
	op(72, 6, 0, 35, 0) # member offset
	op(71, 9, 34, 0) # DescriptorSet
	op(71, 9, 33, 0) # Binding
	op(19, 1) # void
	op(33, 2, 1) # function type
	op(21, 3, 32, 0) # uint32
	op(23, 4, 3, 3) # uvec3
	op(29, 5, 3) # runtime array
	op(30, 6, 5) # block
	op(32, 7, 12, 6) # storage buffer pointer to block
	op(32, 8, 12, 3) # storage buffer pointer to uint
	op(32, 11, 1, 4) # input pointer
	op(43, 3, 12, 0)
	op(43, 3, 13, MULTIPLIER)
	op(43, 3, 14, increment & 0xffffffff)
	op(59, 7, 9, 12)
	op(59, 11, 10, 1)
	op(54, 1, 20, 0, 2)
	op(248, 21)
	op(61, 4, 22, 10)
	op(81, 3, 23, 22, 0)
	op(65, 8, 24, 9, 12, 23)
	op(61, 3, 25, 24)
	op(132, 3, 26, 25, 13)
	op(128, 3, 27, 26, 14)
	op(62, 24, 27)
	# volatile round trips preserve output while deliberately adding memory work
	for i in range(extra_rounds):
		op(61, 3, 28+i, 24, 1)
		op(62, 24, 28+i, 1)
	op(253)
	op(56)
	return struct.pack(f'<{len(words)}I', *words)


def generate(directory, groups, seed=322):
	if type(groups) is not int or not 1 <= groups <= 65535:
		raise ValueError('invalid control dispatch groups')
	root=Path(directory);root.mkdir(parents=True, exist_ok=True)
	rng=random.Random(seed)
	values=[rng.getrandbits(32) for _ in range(groups*LOCAL_SIZE)]
	(root/'affine.spv').write_bytes(affine_spirv())
	(root/'wrong.spv').write_bytes(affine_spirv(INCREMENT+1))
	(root/'slow.spv').write_bytes(affine_spirv(extra_rounds=SLOW_ROUNDS))
	(root/'input.bin').write_bytes(struct.pack(f'<{len(values)}I',*values))
	# independent CPU oracle for the intended arithmetic, never candidate output
	expected=[(v*1664525+1013904223)&0xffffffff for v in values]
	(root/'expected.bin').write_bytes(struct.pack(f'<{len(expected)}I',*expected))
	return {'protocol':1,'entry':'main','local_size':[LOCAL_SIZE,1,1],'groups_x':groups,'bindings':[{'binding':0,'type':'storage','input':'input.bin','expected':'expected.bin'}], 'source':'independent synthetic SPIR-V control, not production DXIL'}
