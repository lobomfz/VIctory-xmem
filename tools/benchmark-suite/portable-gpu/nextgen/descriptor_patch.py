"""Bounded, fully populated buffer descriptor arrays on top of subgroup_patch.
No unbounded heap, partially bound descriptors, images, samplers or BDA.
"""

PYTHON_EDITS=[
	("return binding_key(binding['binding'], binding.get('set', 0))", "return binding_key(binding['binding'], binding.get('set', 0)) + (f\"_e{binding['element']}\" if 'element' in binding else '')"),
	('def inspect_spirv(path):', '''def manifest_layout(items):
	kinds, shapes = {}, {}
	for b in items:
		key = binding_key(b['binding'], b.get('set',0))
		if key in kinds and kinds[key]!=b['type']:
			raise ValueError('mixed descriptor types within a binding')
		kinds[key]=b['type']
		element=b.get('element')
		if key in shapes and (element is None or None in shapes[key]):
			raise ValueError('mixed or duplicate scalar/array descriptor binding')
		if element in shapes.setdefault(key,set()):raise ValueError('duplicate descriptor element')
		shapes[key].add(element)
	arrays={}
	for key,indices in shapes.items():
		if indices=={None}: continue
		if any(type(i) is not int or not 0<=i<8 for i in indices) or indices!=set(range(len(indices))):
			raise ValueError('descriptor array must be fully populated from element zero')
		arrays[key]=len(indices)
	return kinds,arrays


def inspect_spirv(path):'''),
	('counts = {}\n\ti = 5','counts = {}\n\tarrays, constants = {}, {}\n\ti = 5'),
	('minimum = {17:1,15:3,16:2,71:2,32:3,59:3}.get(op,0)','minimum = {17:1,15:3,16:2,71:2,32:3,59:3,28:3,29:2,43:3}.get(op,0)'),
	('elif op == 32:\n\t\t\tpointers[a[0]] = (a[1], a[2])', '''elif op == 28:
			arrays[a[0]]=(a[1],a[2])
		elif op == 29:
			arrays[a[0]]=(a[1],None)
		elif op == 43 and len(a)==3:
			constants[a[1]]=a[2]
		elif op == 32:
			pointers[a[0]] = (a[1], a[2])'''),
	('unsupported = set(capabilities) - {0, 1, 5345, *subgroup_ops}  # scoped 32-bit subgroup operations', '''descriptor_ops={28:1,30:2,5301:0,5302:4,5306:8,5308:16}
	required_descriptor_ops=0
	for cap in capabilities:
		required_descriptor_ops |= descriptor_ops.get(cap,0)
	unsupported = set(capabilities) - {0, 1, 5345, *subgroup_ops, *descriptor_ops}'''),
	('bindings = {}\n\tfor var, (pointer, storage) in variables.items():','bindings = {}\n\tdescriptor_arrays={}\n\tfor var, (pointer, storage) in variables.items():'),
	("pointee = pointers[pointer][1]\n\t\ttags = decorations.get(pointee, {})", '''pointee = pointers[pointer][1]
		array_length = None
		is_array = pointee in arrays
		if is_array:
			pointee,length_id=arrays[pointee]
			if length_id is not None:
				array_length=constants.get(length_id)
				if type(array_length) is not int or not 1<=array_length<=8:
					raise ValueError('fixed descriptor array length is not supported')
			elif not required_descriptor_ops & 4:
				raise ValueError('runtime descriptor array capability missing')
		tags = decorations.get(pointee, {})'''),
	("bindings[binding] = kind\n\treturn {'entry':", "bindings[binding] = kind\n\t\tif is_array: descriptor_arrays[binding]=array_length\n\treturn {'entry':"),
	("'required_subgroup_ops': required_subgroup_ops, 'bytes':", "'descriptor_arrays':descriptor_arrays, 'required_descriptor_ops':required_descriptor_ops, 'required_subgroup_ops': required_subgroup_ops, 'bytes':"),
	('binding = binding_key(index, set_index)\n\t\tif binding in seen', '''if 'element' in b and (type(b['element']) is not int or not 0<=b['element']<8):
			raise ValueError('invalid descriptor array element')
		binding = manifest_binding_key(b)
		if binding in seen'''),
	("if all(files[f'{key}/input'] == files[f'{key}/expected'] for key in seen):", "manifest_layout(m['bindings'])\n\tif all(files[f'{key}/input'] == files[f'{key}/expected'] for key in seen):"),
	("bindings = {manifest_binding_key(b): b['type'] for b in manifest['bindings']}\n\tif info['bindings'] != bindings:", '''bindings,arrays=manifest_layout(manifest['bindings'])
	declared=info.get('descriptor_arrays',{})
	if set(arrays)!=set(declared) or any(declared[k] is not None and declared[k]!=v for k,v in arrays.items()):
		raise ValueError('shader descriptor array shape differs from fully populated manifest')
	if info['bindings'] != bindings:'''),
	('device = choose_device(items, args.mode, args.device, min_api)', '''descriptor_required=bi.get('required_descriptor_ops',0)|ci.get('required_descriptor_ops',0)
	if descriptor_required:
		items=[d for d in items if d.get('descriptor_features',0)&descriptor_required==descriptor_required]
		if not items:raise RuntimeError('required descriptor indexing features unavailable')
	device = choose_device(items, args.mode, args.device, min_api)'''),
]

CPP_EDITS=[
	('#include <array>','#include <array>\n#include <map>'),
	('static void device_json(VkPhysicalDevice device, uint32_t index){', '''static uint32_t descriptor_features(VkPhysicalDevice device, uint32_t api){
	VkPhysicalDeviceFeatures core{}; vkGetPhysicalDeviceFeatures(device,&core);
	uint32_t bits=(core.shaderUniformBufferArrayDynamicIndexing ? 1u : 0u) | (core.shaderStorageBufferArrayDynamicIndexing ? 2u : 0u);
	if(api>=VK_API_VERSION_1_2){
		VkPhysicalDeviceDescriptorIndexingFeatures indexing{}; indexing.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES;
		VkPhysicalDeviceFeatures2 f{}; f.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2; f.pNext=&indexing;
		vkGetPhysicalDeviceFeatures2(device,&f);
		bits|=(indexing.runtimeDescriptorArray ? 4u : 0u)|(indexing.shaderUniformBufferArrayNonUniformIndexing ? 8u : 0u)|(indexing.shaderStorageBufferArrayNonUniformIndexing ? 16u : 0u);
	}
	return bits;
}
static uint32_t advanced_feature_flags(VkPhysicalDevice device, uint32_t api){
	if(api<VK_API_VERSION_1_2) return 0;
	uint32_t count=0;
	check(vkEnumerateDeviceExtensionProperties(device,nullptr,&count,nullptr),"query advanced extensions");
	std::vector<VkExtensionProperties> extensions(count);
	check(vkEnumerateDeviceExtensionProperties(device,nullptr,&count,extensions.data()),"read advanced extensions");
	extensions.resize(count);
	auto has=[&](const char* name){return std::any_of(extensions.begin(),extensions.end(),[&](const auto& e){return std::strcmp(e.extensionName,name)==0;});};
	VkPhysicalDeviceMeshShaderFeaturesEXT mesh{}; mesh.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT;
	VkPhysicalDeviceRayQueryFeaturesKHR ray{}; ray.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR;
	VkPhysicalDeviceAccelerationStructureFeaturesKHR accel{}; accel.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR;
	VkPhysicalDeviceBufferDeviceAddressFeatures address{}; address.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES;
	VkPhysicalDeviceFeatures2 features{}; features.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
	bool mesh_ext=has("VK_EXT_mesh_shader");
	bool ray_ext=has("VK_KHR_ray_query") && has("VK_KHR_acceleration_structure") && has("VK_KHR_deferred_host_operations");
	if(mesh_ext){mesh.pNext=features.pNext;features.pNext=&mesh;}
	if(ray_ext){address.pNext=features.pNext;accel.pNext=&address;ray.pNext=&accel;features.pNext=&ray;}
	if(features.pNext) vkGetPhysicalDeviceFeatures2(device,&features);
	auto q=queues(device);
	bool graphics=std::any_of(q.begin(),q.end(),[](const auto& x){return x.queueCount && (x.queueFlags&VK_QUEUE_GRAPHICS_BIT);});
	return (mesh_ext && mesh.meshShader && graphics ? 1u : 0u)|(mesh_ext && mesh.meshShader && mesh.taskShader && graphics ? 2u : 0u)|(ray_ext && ray.rayQuery && accel.accelerationStructure && address.bufferDeviceAddress && queue_index(device)>=0 ? 4u : 0u);
}
static void device_json(VkPhysicalDevice device, uint32_t index){'''),
	('<< ",\\\"subgroup_stages\\\":" << subgroup.supportedStages','<< ",\\\"subgroup_stages\\\":" << subgroup.supportedStages\n\t\t<< ",\\\"descriptor_features\\\":" << descriptor_features(device,p.apiVersion)\n\t\t<< ",\\\"advanced_feature_flags\\\":" << advanced_feature_flags(device,p.apiVersion)'),
	('uint32_t binding = 0;\n\tVkDescriptorType type', 'uint32_t binding = 0;\n\tuint32_t element = 0;\n\tbool descriptor_array = false;\n\tVkDescriptorType type'),
	('VkSubgroupFeatureFlags required_subgroups = 0;','VkSubgroupFeatureFlags required_subgroups = 0;\n\tuint32_t required_descriptors=0;'),
	('else if(cap!=0 && cap!=1) throw std::runtime_error("unsupported SPIR-V capability");', '''else if(cap==28) required_descriptors|=1;
			else if(cap==30) required_descriptors|=2;
			else if(cap==5302) required_descriptors|=4;
			else if(cap==5306) required_descriptors|=8;
			else if(cap==5308) required_descriptors|=16;
			else if(cap!=0 && cap!=1 && cap!=5301) throw std::runtime_error("unsupported SPIR-V capability");'''),
	('run_state s; std::set<std::pair<uint32_t, uint32_t>> seen; uint64_t input_bytes = 0;', '''run_state s; uint64_t input_bytes = 0;
	std::map<std::pair<uint32_t,uint32_t>,std::pair<bool,std::set<uint32_t>>> shapes;
	if((descriptor_features(physical,props.apiVersion)&required_descriptors)!=required_descriptors)
		throw std::runtime_error("required descriptor indexing features unavailable");'''),
	('b.binding = number(binding.c_str(), 1024);\n\t\tset_count = std::max(set_count, b.set + 1);\n\t\tif(!seen.emplace(b.set, b.binding).second) throw std::runtime_error("duplicate binding");', '''auto suffix=binding.find("_e");
		if(suffix!=std::string::npos){ b.descriptor_array=true; b.element=number(binding.substr(suffix+2).c_str(),7); binding.erase(suffix); }
		b.binding = number(binding.c_str(), 1024);
		set_count = std::max(set_count, b.set + 1);
		auto& shape=shapes[{b.set,b.binding}];
		if(!shape.second.empty() && shape.first!=b.descriptor_array) throw std::runtime_error("mixed scalar/array binding");
		shape.first=b.descriptor_array;
		if(!shape.second.insert(b.element).second) throw std::runtime_error("duplicate descriptor element");'''),
	('if(s.buffers.size() > 8) throw std::runtime_error("at most eight buffer bindings supported");','''if(s.buffers.size() > 8) throw std::runtime_error("at most eight buffer elements supported");
	for(const auto& item:shapes){
		const auto& elements=item.second.second;
		if(elements.empty() || *elements.rbegin()+1!=elements.size()) throw std::runtime_error("descriptor array not fully populated");
	}'''),
	('dc.enabledExtensionCount = static_cast<uint32_t>(extensions.size()); dc.ppEnabledExtensionNames = extensions.data();', '''VkPhysicalDeviceFeatures enabled_core{};
	enabled_core.shaderUniformBufferArrayDynamicIndexing=(required_descriptors&1)!=0;
	enabled_core.shaderStorageBufferArrayDynamicIndexing=(required_descriptors&2)!=0;
	dc.pEnabledFeatures=&enabled_core;
	VkPhysicalDeviceDescriptorIndexingFeatures indexing{};
	if(required_descriptors&28){
		indexing.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES;
		indexing.runtimeDescriptorArray=(required_descriptors&4)!=0;
		indexing.shaderUniformBufferArrayNonUniformIndexing=(required_descriptors&8)!=0;
		indexing.shaderStorageBufferArrayNonUniformIndexing=(required_descriptors&16)!=0;
		if(vulkan_memory_model) indexing.pNext=&memory_model;
		dc.pNext=&indexing;
	}
	dc.enabledExtensionCount = static_cast<uint32_t>(extensions.size()); dc.ppEnabledExtensionNames = extensions.data();'''),
	('bindings[b.set].push_back({b.binding, b.type, 1, VK_SHADER_STAGE_COMPUTE_BIT, nullptr});', '''auto& layouts=bindings[b.set];
		auto it=std::find_if(layouts.begin(),layouts.end(),[&](const auto& x){return x.binding==b.binding;});
		if(it==layouts.end()) layouts.push_back({b.binding,b.type,static_cast<uint32_t>(shapes.at({b.set,b.binding}).second.size()),VK_SHADER_STAGE_COMPUTE_BIT,nullptr});
		else if(it->descriptorType!=b.type) throw std::runtime_error("mixed descriptor types");'''),
	('w.dstBinding = b.binding; w.descriptorCount = 1;', 'w.dstBinding = b.binding; w.dstArrayElement=b.element; w.descriptorCount = 1;'),
	('((b.set ? "1-" : "")+std::to_string(b.binding)+".bin")','((b.set ? "1-" : "")+std::to_string(b.binding)+(b.descriptor_array ? "_e"+std::to_string(b.element) : "")+".bin")'),
]
