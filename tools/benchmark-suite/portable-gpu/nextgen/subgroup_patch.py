"""Opt-in source patch for the existing compute runner's 32-bit subgroup ops.
Explicit support checks; ordinary buffer-only shaders keep the old restrictions.
Run in a separate clean worktree; review and commit this change separately.
"""
import argparse
import hashlib
import os
import stat
import tempfile
from pathlib import Path
import subprocess

BASE='bcf7c9c979664c555b27c667d1b586e6a15dd0d1'
BLOBS={'bench.py':'b28b57b5f485694a98c3204e67c30ef6cfba2aa1','src/main.cpp':'ef017b138e4f44060005615c64211f72c1cab2d1'}


def blob_id(data):
	return hashlib.sha1(f'blob {len(data)}\0'.encode()+data).hexdigest()


def atomic_source(path,data):
	mode=stat.S_IMODE(path.stat().st_mode)
	fd,tmp=tempfile.mkstemp(prefix='patch-',dir=path.parent)
	try:
		with os.fdopen(fd,'wb') as f:f.write(data)
		os.chmod(tmp,mode)
		os.replace(tmp,path)
	finally:Path(tmp).unlink(missing_ok=True)



def replace_once(text, old, new):
	if text.count(old)!=1:raise ValueError('expected one exact patch anchor: '+old[:100])
	return text.replace(old,new,1)


PYTHON_EDITS=[
	('if words[1] > 0x00010600:', 'if words[1] not in range(0x00010000,0x00010601,0x100):'),
	("target_env = 'vulkan1.3' if words[1] > 0x00010300 else 'vulkan1.1'", "target_env = 'vulkan1.3' if words[1]>0x00010500 else 'vulkan1.2' if words[1]>0x00010300 else 'vulkan1.1'"),
	("min_api = 0x403000 if 'vulkan1.3' in (bi['target_env'], ci['target_env']) else 0x401000", "min_api = max({'vulkan1.1':0x401000,'vulkan1.2':0x402000,'vulkan1.3':0x403000}[info['target_env']] for info in (bi,ci))"),
	('unsupported = set(capabilities) - {0, 1, 5345}  # Matrix, Shader, VulkanMemoryModel',
	 'subgroup_ops = {61:1, 62:2, 63:4, 64:8, 65:16, 66:32}\n\trequired_subgroup_ops = 0\n\tfor cap in capabilities:\n\t\trequired_subgroup_ops |= subgroup_ops.get(cap, 0)\n\tunsupported = set(capabilities) - {0, 1, 5345, *subgroup_ops}  # scoped 32-bit subgroup operations'),
	("'bytes': len(data), 'instructions_total': sum(counts.values()),", "'requires_vulkan_memory_model': 5345 in capabilities, 'required_subgroup_ops': required_subgroup_ops, 'bytes': len(data), 'instructions_total': sum(counts.values()),"),
	('device = choose_device(devices(runner,deadline), args.mode, args.device, min_api)',
	 "required = bi.get('required_subgroup_ops',0) | ci.get('required_subgroup_ops',0)\n\titems = devices(runner,deadline)\n\tif bi.get('requires_vulkan_memory_model') or ci.get('requires_vulkan_memory_model'):\n\t\tmin_api=max(min_api,0x402000)\n\t\titems=[d for d in items if d.get('vulkan_memory_model') is True]\n\t\tif not items:raise RuntimeError('required Vulkan memory model unavailable')\n\tif required:\n\t\titems = [d for d in items if d.get('subgroup_stages',0) & 32 and d.get('subgroup_operations',0) & required == required]\n\t\tif not items: raise RuntimeError('required compute subgroup capabilities unavailable')\n\tdevice = choose_device(items, args.mode, args.device, min_api)"),
]
CPP_EDITS=[
	('static void device_json(VkPhysicalDevice device, uint32_t index){', '''static bool supports_vulkan_memory_model(VkPhysicalDevice device, uint32_t api){
	if(api<VK_API_VERSION_1_2) return false;
	VkPhysicalDeviceVulkanMemoryModelFeatures model{}; model.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_MEMORY_MODEL_FEATURES;
	VkPhysicalDeviceFeatures2 features{}; features.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2; features.pNext=&model;
	vkGetPhysicalDeviceFeatures2(device,&features);
	return model.vulkanMemoryModel==VK_TRUE;
}
static void device_json(VkPhysicalDevice device, uint32_t index){'''),
	('if(words[1] > 0x00010600 || (words[1] > 0x00010300 && props.apiVersion < VK_API_VERSION_1_3))', 'if(words[1]<0x00010000 || words[1]>0x00010600 || (words[1]&0xff) || (words[1]>0x00010500 && props.apiVersion<VK_API_VERSION_1_3) || (words[1]>0x00010300 && props.apiVersion<VK_API_VERSION_1_2))'),
	('throw std::runtime_error("SPIR-V 1.4 through 1.6 requires a Vulkan 1.3 device");', 'throw std::runtime_error("unsupported SPIR-V version for this Vulkan device");'),
	('<< ",\\\"subgroup_operations\\\":" << subgroup.supportedOperations', '<< ",\\\"subgroup_operations\\\":" << subgroup.supportedOperations\n\t\t<< ",\\\"subgroup_stages\\\":" << subgroup.supportedStages\n\t\t<< ",\\\"vulkan_memory_model\\\":" << (supports_vulkan_memory_model(device,p.apiVersion) ? "true" : "false")'),
	('bool vulkan_memory_model = false;', 'bool vulkan_memory_model = false;\n\tVkSubgroupFeatureFlags required_subgroups = 0;'),
	('if(op==17 && count==2 && words[at+1]==5345) vulkan_memory_model = true;',
	 '''if(op==17 && count==2){
			uint32_t cap=words[at+1];
			if(cap==5345) vulkan_memory_model = true;
			else if(cap>=61 && cap<=66) required_subgroups |= 1u << (cap-61);
			else if(cap!=0 && cap!=1) throw std::runtime_error("unsupported SPIR-V capability");
		}'''),
	('if(local_modes!=1) throw std::runtime_error("one fixed LocalSize required");',
	 '''if(required_subgroups){
		VkPhysicalDeviceSubgroupProperties subgroup{}; subgroup.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES;
		VkPhysicalDeviceProperties2 p2{}; p2.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2; p2.pNext=&subgroup;
		vkGetPhysicalDeviceProperties2(physical,&p2);
		if(!(subgroup.supportedStages & VK_SHADER_STAGE_COMPUTE_BIT) || (subgroup.supportedOperations & required_subgroups)!=required_subgroups)
			throw std::runtime_error("required compute subgroup capabilities unavailable");
	}
	if(local_modes!=1) throw std::runtime_error("one fixed LocalSize required");'''),
]


def transform(source,edits):
	for old,new in edits:source=replace_once(source,old,new)
	return source


def patch(repo,apply=False,arrays=False):
	repo=Path(repo).resolve(strict=True)
	def git(*args):return subprocess.check_output(['git','-C',str(repo),*args],text=True,timeout=30).strip()
	if Path(git('rev-parse','--show-toplevel')).resolve()!=repo:raise ValueError('provide the repository root')
	actual=git('rev-parse','HEAD')
	if actual!=BASE:raise ValueError('subgroup patch requires exact #10 base')
	if git('diff','--name-only','HEAD'):raise ValueError('tracked modifications present')
	root=repo/'tools/benchmark-suite/portable-gpu'
	paths=[(root/'bench.py',PYTHON_EDITS),(root/'src/main.cpp',CPP_EDITS)]
	staged=[]
	if arrays:import descriptor_patch
	for p,edits in paths:
		if not p.is_file() or any(x.is_symlink() for x in (p,*p.parents) if repo in x.parents):raise ValueError('missing or symlinked original source')
		old=p.read_bytes();normalized=old.replace(b'\r\n',b'\n')
		if blob_id(normalized)!=BLOBS[p.relative_to(root).as_posix()]:raise ValueError('original source blob differs from pinned base')
		text=normalized.decode('utf-8');new=transform(text,edits)
		if arrays:new=transform(new,descriptor_patch.PYTHON_EDITS if p.suffix=='.py' else descriptor_patch.CPP_EDITS)
		if p.suffix=='.py':compile(new,str(p),'exec')
		new=new.encode('utf-8')
		if b'\r\n' in old:new=new.replace(b'\n',b'\r\n')
		staged.append((p,old,new))
	if apply:
		if subprocess.check_output(['git','-C',str(repo),'diff','--name-only','HEAD'],text=True,timeout=30).strip():raise ValueError('tracked modifications present')
		written=[]
		try:
			for p,old,new in staged:
				if p.read_bytes()!=old:raise ValueError('source changed during patch')
				atomic_source(p,new);written.append((p,old,new))
		except BaseException:
			for p,old,new in reversed(written):
				if p.read_bytes()==new:atomic_source(p,old)
				else:raise RuntimeError('source changed during rollback; preserve worktree for inspection')
			raise
	return len(staged)


def main():
	p=argparse.ArgumentParser(description=__doc__);p.add_argument('--repo',required=True);p.add_argument('--apply',action='store_true');p.add_argument('--arrays',action='store_true');a=p.parse_args()
	print(f'{patch(a.repo,a.apply,a.arrays)} files: '+('patched' if a.apply else 'preflight only'))


if __name__=='__main__':main()
