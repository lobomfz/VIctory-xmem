// Standalone compute runner. No game files or project runtime dependencies.
#include <vulkan/vulkan.h>
#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <iomanip>
#include <limits>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>
#include <utility>
#include <array>
#include <map>

namespace fs = std::filesystem;
using clock_type = std::chrono::steady_clock;
using bytes = std::vector<uint8_t>;

static void check(VkResult result, const char* operation){
	if(result != VK_SUCCESS) throw std::runtime_error(std::string(operation) + ": VkResult " + std::to_string(result));
}
static double elapsed_ms(clock_type::time_point start){
	return std::chrono::duration<double, std::milli>(clock_type::now() - start).count();
}
static std::string quoted(const std::string& value){
	std::string result = "\"";
	for(unsigned char c : value){
		if(c == '\\' || c == '"') result += '\\';
		if(c < 32){
			const char* hex = "0123456789abcdef";
			result += "\\u00";
			result += hex[c >> 4]; result += hex[c & 15];
		}else result += static_cast<char>(c);
	}
	return result + '"';
}
static bytes read_file(const fs::path& path){
	std::ifstream f(path, std::ios::binary | std::ios::ate);
	if(!f) throw std::runtime_error("cannot open " + path.string());
	auto n = f.tellg();
	if(n <= 0 || n > 64 * 1024 * 1024) throw std::runtime_error("invalid file size");
	bytes data(static_cast<size_t>(n));
	f.seekg(0);
	if(!f.read(reinterpret_cast<char*>(data.data()), static_cast<std::streamsize>(data.size()))) throw std::runtime_error("short read");
	return data;
}
static uint32_t number(const char* arg, uint32_t max){
	std::string s(arg); size_t used = 0;
	auto n = std::stoull(s, &used);
	if(used != s.size() || n > max) throw std::runtime_error("invalid numeric argument: " + s);
	return static_cast<uint32_t>(n);
}
struct instance_state {
	VkInstance instance = VK_NULL_HANDLE;
	std::vector<VkPhysicalDevice> devices;
	instance_state(){
		uint32_t count = 0;
		check(vkEnumerateInstanceExtensionProperties(nullptr, &count, nullptr), "enumerate instance extensions");
		std::vector<VkExtensionProperties> props(count);
		check(vkEnumerateInstanceExtensionProperties(nullptr, &count, props.data()), "instance extensions");
		std::vector<const char*> extensions;
		VkInstanceCreateFlags flags = 0;
		for(const auto& p : props){
			if(std::strcmp(p.extensionName, "VK_KHR_portability_enumeration") == 0){
				extensions.push_back("VK_KHR_portability_enumeration"); flags |= VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR;
			}
			if(std::strcmp(p.extensionName, "VK_KHR_get_physical_device_properties2") == 0) extensions.push_back("VK_KHR_get_physical_device_properties2");
		}
		VkApplicationInfo app{}; app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
		uint32_t api_version = VK_API_VERSION_1_0;
		check(vkEnumerateInstanceVersion(&api_version), "query Vulkan loader version");
		app.pApplicationName = "victory-portable-gpu";
		app.apiVersion = std::min(api_version, VK_API_VERSION_1_3);
		VkInstanceCreateInfo ci{}; ci.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
		ci.pApplicationInfo = &app; ci.flags = flags;
		ci.enabledExtensionCount = static_cast<uint32_t>(extensions.size()); ci.ppEnabledExtensionNames = extensions.data();
		check(vkCreateInstance(&ci, nullptr, &instance), "create instance (Vulkan 1.1 loader required)");
		try {
			check(vkEnumeratePhysicalDevices(instance, &count, nullptr), "enumerate physical devices");
			devices.resize(count);
			if(count) check(vkEnumeratePhysicalDevices(instance, &count, devices.data()), "physical devices");
			devices.resize(count);
		}catch(...){ vkDestroyInstance(instance, nullptr); throw; }
	}
	~instance_state(){ if(instance) vkDestroyInstance(instance, nullptr); }
	instance_state(const instance_state&) = delete;
};
static std::vector<VkQueueFamilyProperties> queues(VkPhysicalDevice device){
	uint32_t n = 0; vkGetPhysicalDeviceQueueFamilyProperties(device, &n, nullptr);
	std::vector<VkQueueFamilyProperties> result(n); vkGetPhysicalDeviceQueueFamilyProperties(device, &n, result.data()); return result;
}
static int queue_index(VkPhysicalDevice device){
	auto q = queues(device); int fallback = -1;
	for(size_t i=0; i<q.size(); ++i){
		if(!(q[i].queueFlags & VK_QUEUE_COMPUTE_BIT) || !q[i].queueCount) continue;
		if(q[i].timestampValidBits) return static_cast<int>(i);
		if(fallback < 0) fallback = static_cast<int>(i);
	}
	return fallback;
}
static bool supports_vulkan_memory_model(VkPhysicalDevice device, uint32_t api){
	if(api<VK_API_VERSION_1_2) return false;
	VkPhysicalDeviceVulkanMemoryModelFeatures model{}; model.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_MEMORY_MODEL_FEATURES;
	VkPhysicalDeviceFeatures2 features{}; features.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2; features.pNext=&model;
	vkGetPhysicalDeviceFeatures2(device,&features);
	return model.vulkanMemoryModel==VK_TRUE;
}
static uint32_t descriptor_features(VkPhysicalDevice device, uint32_t api){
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
static void device_json(VkPhysicalDevice device, uint32_t index){
	VkPhysicalDeviceProperties p{}; vkGetPhysicalDeviceProperties(device, &p);
	VkPhysicalDeviceIDProperties id{}; id.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES;
	VkPhysicalDeviceSubgroupProperties subgroup{}; subgroup.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES;
	if(p.apiVersion >= VK_API_VERSION_1_1){
		VkPhysicalDeviceProperties2 p2{}; p2.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
		p2.pNext = &id; id.pNext = &subgroup; vkGetPhysicalDeviceProperties2(device, &p2);
	}
	int family = queue_index(device); auto q = queues(device);
	std::cout << "{\"index\":" << index << ",\"device\":" << quoted(p.deviceName)
		<< ",\"vendor_id\":" << p.vendorID << ",\"device_id\":" << p.deviceID
		<< ",\"driver_version\":" << p.driverVersion << ",\"api_version\":" << p.apiVersion
		<< ",\"device_type\":" << p.deviceType << ",\"software\":" << (p.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU ? "true" : "false")
		<< ",\"queue_family\":" << family << ",\"timestamp_bits\":" << (family < 0 ? 0 : q[family].timestampValidBits)
		<< ",\"timestamp_period_ns\":" << p.limits.timestampPeriod << ",\"pipeline_cache_uuid\":\"";
	for(auto b : p.pipelineCacheUUID) std::cout << std::hex << std::setw(2) << std::setfill('0') << unsigned(b);
	std::cout << std::dec << "\",\"device_uuid\":\"";
	for(auto b : id.deviceUUID) std::cout << std::hex << std::setw(2) << std::setfill('0') << unsigned(b);
	std::cout << std::dec << "\",\"driver_uuid\":\"";
	for(auto b : id.driverUUID) std::cout << std::hex << std::setw(2) << std::setfill('0') << unsigned(b);
	std::cout << std::dec << "\",\"subgroup_size\":" << subgroup.subgroupSize
		<< ",\"subgroup_operations\":" << subgroup.supportedOperations
		<< ",\"subgroup_stages\":" << subgroup.supportedStages
		<< ",\"descriptor_features\":" << descriptor_features(device,p.apiVersion)
		<< ",\"advanced_feature_flags\":" << advanced_feature_flags(device,p.apiVersion)
		<< ",\"vulkan_memory_model\":" << (supports_vulkan_memory_model(device,p.apiVersion) ? "true" : "false")
		<< ",\"compute_limits\":{\"local_size\":[" << p.limits.maxComputeWorkGroupSize[0] << ','
		<< p.limits.maxComputeWorkGroupSize[1] << ',' << p.limits.maxComputeWorkGroupSize[2]
		<< "],\"invocations\":" << p.limits.maxComputeWorkGroupInvocations
		<< ",\"groups_x\":" << p.limits.maxComputeWorkGroupCount[0] << "}}";
}
struct buffer_state {
	uint32_t set = 0;
	uint32_t binding = 0;
	uint32_t element = 0;
	bool descriptor_array = false;
	VkDescriptorType type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
	bytes initial;
	VkBuffer buffer = VK_NULL_HANDLE;
	VkDeviceMemory memory = VK_NULL_HANDLE;
	void* mapped = nullptr;
	VkDeviceSize allocation = 0;
	bool coherent = false;
	VkMemoryPropertyFlags memory_flags = 0;
};
struct run_state {
	VkDevice device = VK_NULL_HANDLE;
	std::array<VkDescriptorSetLayout, 2> layouts{};
	VkPipelineLayout pipeline_layout = VK_NULL_HANDLE;
	VkShaderModule shader = VK_NULL_HANDLE;
	VkPipeline pipeline = VK_NULL_HANDLE;
	VkDescriptorPool descriptor_pool = VK_NULL_HANDLE;
	VkCommandPool command_pool = VK_NULL_HANDLE;
	VkQueryPool query_pool = VK_NULL_HANDLE;
	VkFence fence = VK_NULL_HANDLE;
	std::vector<buffer_state> buffers;
	~run_state(){
		if(!device) return;
		// each successful submission has completed before cleanup
		if(fence) vkDestroyFence(device, fence, nullptr);
		if(query_pool) vkDestroyQueryPool(device, query_pool, nullptr);
		if(command_pool) vkDestroyCommandPool(device, command_pool, nullptr);
		if(pipeline) vkDestroyPipeline(device, pipeline, nullptr);
		if(shader) vkDestroyShaderModule(device, shader, nullptr);
		if(pipeline_layout) vkDestroyPipelineLayout(device, pipeline_layout, nullptr);
		if(descriptor_pool) vkDestroyDescriptorPool(device, descriptor_pool, nullptr);
		for(auto layout : layouts) if(layout) vkDestroyDescriptorSetLayout(device, layout, nullptr);
		for(auto& b : buffers){
			if(b.mapped) vkUnmapMemory(device, b.memory);
			if(b.buffer) vkDestroyBuffer(device, b.buffer, nullptr);
			if(b.memory) vkFreeMemory(device, b.memory, nullptr);
		}
		vkDestroyDevice(device, nullptr);
	}
};
static void run(instance_state& instance, int argc, char** argv){
	// run shader entry groups_x samples warmups device output_dir [binding type input]...
	if(argc < 12 || (argc - 9) % 3) throw std::runtime_error("invalid run arguments");
	auto start = clock_type::now();
	const auto shader_bytes = read_file(argv[2]);
	if(shader_bytes.size() % 4 || shader_bytes.size() < 20) throw std::runtime_error("invalid SPIR-V size");
	std::vector<uint32_t> words(shader_bytes.size()/4); std::memcpy(words.data(), shader_bytes.data(), shader_bytes.size());
	if(words[0] != 0x07230203) throw std::runtime_error("invalid SPIR-V magic");
	uint32_t groups = number(argv[4], 65535), samples = number(argv[5], 256), warmups = number(argv[6], 64), index = number(argv[7], 1024);
	if(!groups || !samples || index >= instance.devices.size()) throw std::runtime_error("invalid workload or device index");
	fs::path out_dir = argv[8]; fs::create_directories(out_dir);
	auto physical = instance.devices[index]; auto q = queues(physical); int family = queue_index(physical);
	if(family < 0) throw std::runtime_error("device lacks compute queue");
	VkPhysicalDeviceProperties props{}; vkGetPhysicalDeviceProperties(physical, &props);
	if(props.apiVersion < VK_API_VERSION_1_1) throw std::runtime_error("Vulkan 1.1 physical device required");
	// validate the single fixed LocalSize against the actual device limits
	std::array<uint32_t,3> local{}; uint32_t local_modes = 0;
	bool vulkan_memory_model = false;
	VkSubgroupFeatureFlags required_subgroups = 0;
	uint32_t required_descriptors=0;
	if(words[1]<0x00010000 || words[1]>0x00010600 || (words[1]&0xff) || (words[1]>0x00010500 && props.apiVersion<VK_API_VERSION_1_3) || (words[1]>0x00010300 && props.apiVersion<VK_API_VERSION_1_2))
		throw std::runtime_error("unsupported SPIR-V version for this Vulkan device");
	for(size_t at=5; at<words.size();){
		uint32_t count=words[at]>>16, op=words[at]&0xffff;
		if(!count || count>words.size()-at) throw std::runtime_error("invalid SPIR-V instruction");
		if(op==16 && count==6 && words[at+2]==17){ local={words[at+3],words[at+4],words[at+5]}; ++local_modes; }
		if(op==17 && count==2){
			uint32_t cap=words[at+1];
			if(cap==5345) vulkan_memory_model = true;
			else if(cap>=61 && cap<=66) required_subgroups |= 1u << (cap-61);
			else if(cap==28) required_descriptors|=1;
			else if(cap==30) required_descriptors|=2;
			else if(cap==5302) required_descriptors|=4;
			else if(cap==5306) required_descriptors|=8;
			else if(cap==5308) required_descriptors|=16;
			else if(cap!=0 && cap!=1 && cap!=5301) throw std::runtime_error("unsupported SPIR-V capability");
		}
		at+=count;
	}
	if(required_subgroups){
		VkPhysicalDeviceSubgroupProperties subgroup{}; subgroup.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES;
		VkPhysicalDeviceProperties2 p2{}; p2.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2; p2.pNext=&subgroup;
		vkGetPhysicalDeviceProperties2(physical,&p2);
		if(!(subgroup.supportedStages & VK_SHADER_STAGE_COMPUTE_BIT) || (subgroup.supportedOperations & required_subgroups)!=required_subgroups)
			throw std::runtime_error("required compute subgroup capabilities unavailable");
	}
	if(local_modes!=1) throw std::runtime_error("one fixed LocalSize required");
	uint64_t invocations=1;
	for(size_t axis=0;axis<3;++axis){
		if(!local[axis] || local[axis]>props.limits.maxComputeWorkGroupSize[axis]) throw std::runtime_error("local size exceeds device limit");
		invocations*=local[axis];
	}
	if(invocations>props.limits.maxComputeWorkGroupInvocations) throw std::runtime_error("local invocation count exceeds device limit");
	if(groups > props.limits.maxComputeWorkGroupCount[0]) throw std::runtime_error("dispatch too large");
	run_state s; uint64_t input_bytes = 0;
	std::map<std::pair<uint32_t,uint32_t>,std::pair<bool,std::set<uint32_t>>> shapes;
	if((descriptor_features(physical,props.apiVersion)&required_descriptors)!=required_descriptors)
		throw std::runtime_error("required descriptor indexing features unavailable");
	uint32_t set_count = 1;
	for(int i=9; i<argc; i+=3){
		buffer_state b;
		std::string binding(argv[i]);
		if(binding.rfind("1-", 0) == 0) { b.set = 1; binding.erase(0, 2); }
		auto suffix=binding.find("_e");
		if(suffix!=std::string::npos){ b.descriptor_array=true; b.element=number(binding.substr(suffix+2).c_str(),7); binding.erase(suffix); }
		b.binding = number(binding.c_str(), 1024);
		set_count = std::max(set_count, b.set + 1);
		auto& shape=shapes[{b.set,b.binding}];
		if(!shape.second.empty() && shape.first!=b.descriptor_array) throw std::runtime_error("mixed scalar/array binding");
		shape.first=b.descriptor_array;
		if(!shape.second.insert(b.element).second) throw std::runtime_error("duplicate descriptor element");
		std::string type(argv[i+1]);
		if(type == "uniform") b.type = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
		else if(type != "storage") throw std::runtime_error("unsupported descriptor type");
		b.initial = read_file(argv[i+2]);
		input_bytes += b.initial.size();
		if(input_bytes > 64ULL * 1024 * 1024) throw std::runtime_error("combined input buffer size exceeds 64 MiB");
		if(b.initial.size() % 4 || b.initial.size() > (b.type == VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER ? props.limits.maxUniformBufferRange : props.limits.maxStorageBufferRange)) throw std::runtime_error("invalid buffer range");
		s.buffers.push_back(std::move(b));
	}
	if(s.buffers.size() > 8) throw std::runtime_error("at most eight buffer elements supported");
	for(const auto& item:shapes){
		const auto& elements=item.second.second;
		if(elements.empty() || *elements.rbegin()+1!=elements.size()) throw std::runtime_error("descriptor array not fully populated");
	}
	if(set_count > props.limits.maxBoundDescriptorSets) throw std::runtime_error("descriptor set count exceeds device limit");
	float priority = 1;
	VkDeviceQueueCreateInfo qi{}; qi.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO; qi.queueFamilyIndex = family; qi.queueCount = 1; qi.pQueuePriorities = &priority;
	uint32_t n = 0; check(vkEnumerateDeviceExtensionProperties(physical, nullptr, &n, nullptr), "device extensions count");
	std::vector<VkExtensionProperties> ep(n); check(vkEnumerateDeviceExtensionProperties(physical, nullptr, &n, ep.data()), "device extensions");
	std::vector<const char*> extensions;
	for(const auto& e : ep) if(std::strcmp(e.extensionName, "VK_KHR_portability_subset") == 0) extensions.push_back("VK_KHR_portability_subset");
	VkDeviceCreateInfo dc{}; dc.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO; dc.queueCreateInfoCount = 1; dc.pQueueCreateInfos = &qi;
	VkPhysicalDeviceVulkanMemoryModelFeatures memory_model{};
	if(vulkan_memory_model) {
		if(props.apiVersion < VK_API_VERSION_1_2) throw std::runtime_error("Vulkan memory model requires Vulkan 1.2");
		memory_model.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_MEMORY_MODEL_FEATURES;
		VkPhysicalDeviceFeatures2 features{}; features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
		features.pNext = &memory_model;
		vkGetPhysicalDeviceFeatures2(physical, &features);
		if(!memory_model.vulkanMemoryModel) throw std::runtime_error("Vulkan memory model unsupported on the device");
		memory_model.vulkanMemoryModelDeviceScope = VK_FALSE;
		memory_model.vulkanMemoryModelAvailabilityVisibilityChains = VK_FALSE;
		dc.pNext = &memory_model;
	}
	VkPhysicalDeviceFeatures enabled_core{};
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
	dc.enabledExtensionCount = static_cast<uint32_t>(extensions.size()); dc.ppEnabledExtensionNames = extensions.data();
	check(vkCreateDevice(physical, &dc, nullptr, &s.device), "create logical device");
	VkQueue queue; vkGetDeviceQueue(s.device, family, 0, &queue);
	VkPhysicalDeviceMemoryProperties mem{}; vkGetPhysicalDeviceMemoryProperties(physical, &mem);
	std::array<std::vector<VkDescriptorSetLayoutBinding>, 2> bindings; uint32_t storage_count = 0, uniform_count = 0; uint64_t allocated = 0;
	for(auto& b : s.buffers){
		VkBufferCreateInfo bi{}; bi.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO; bi.size = b.initial.size();
		bi.usage = b.type == VK_DESCRIPTOR_TYPE_STORAGE_BUFFER ? VK_BUFFER_USAGE_STORAGE_BUFFER_BIT : VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT;
		bi.sharingMode = VK_SHARING_MODE_EXCLUSIVE; check(vkCreateBuffer(s.device, &bi, nullptr, &b.buffer), "create buffer");
		VkMemoryRequirements req{}; vkGetBufferMemoryRequirements(s.device, b.buffer, &req);
		uint32_t mt = mem.memoryTypeCount;
		for(uint32_t i=0; i<mem.memoryTypeCount; ++i){
			const auto required = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
			if((req.memoryTypeBits & (1u<<i)) && (mem.memoryTypes[i].propertyFlags & required) == required){ mt=i; break; }
		}
		// Fall back to noncoherent host-visible memory; flush and invalidate explicitly.
		if(mt == mem.memoryTypeCount){
			for(uint32_t i=0; i<mem.memoryTypeCount; ++i){
				if((req.memoryTypeBits & (1u<<i)) && (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)){ mt=i; break; }
			}
		}
		if(mt == mem.memoryTypeCount) throw std::runtime_error("no host-visible memory type for buffer");
		b.memory_flags = mem.memoryTypes[mt].propertyFlags;
		b.coherent = (b.memory_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) != 0;
		VkMemoryAllocateInfo ai{}; ai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO; ai.allocationSize = req.size; ai.memoryTypeIndex = mt;
		check(vkAllocateMemory(s.device, &ai, nullptr, &b.memory), "allocate buffer memory");
		b.allocation = req.size; allocated += req.size;
		check(vkBindBufferMemory(s.device, b.buffer, b.memory, 0), "bind buffer");
		check(vkMapMemory(s.device, b.memory, 0, req.size, 0, &b.mapped), "map buffer");
		auto& layouts=bindings[b.set];
		auto it=std::find_if(layouts.begin(),layouts.end(),[&](const auto& x){return x.binding==b.binding;});
		if(it==layouts.end()) layouts.push_back({b.binding,b.type,static_cast<uint32_t>(shapes.at({b.set,b.binding}).second.size()),VK_SHADER_STAGE_COMPUTE_BIT,nullptr});
		else if(it->descriptorType!=b.type) throw std::runtime_error("mixed descriptor types");
		if(b.type == VK_DESCRIPTOR_TYPE_STORAGE_BUFFER) ++storage_count; else ++uniform_count;
	}
	if(storage_count>props.limits.maxPerStageDescriptorStorageBuffers || storage_count>props.limits.maxDescriptorSetStorageBuffers ||
		uniform_count>props.limits.maxPerStageDescriptorUniformBuffers || uniform_count>props.limits.maxDescriptorSetUniformBuffers ||
		storage_count+uniform_count>props.limits.maxPerStageResources) throw std::runtime_error("descriptor count exceeds device limit");
	for(uint32_t set=0; set<set_count; ++set) {
		VkDescriptorSetLayoutCreateInfo li{}; li.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO;
		li.bindingCount = static_cast<uint32_t>(bindings[set].size()); li.pBindings = bindings[set].data();
		check(vkCreateDescriptorSetLayout(s.device, &li, nullptr, &s.layouts[set]), "create descriptor layout");
	}
	VkPipelineLayoutCreateInfo pli{}; pli.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO; pli.setLayoutCount = set_count; pli.pSetLayouts = s.layouts.data();
	check(vkCreatePipelineLayout(s.device, &pli, nullptr, &s.pipeline_layout), "create pipeline layout");
	std::vector<VkDescriptorPoolSize> sizes;
	if(storage_count) sizes.push_back({VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, storage_count});
	if(uniform_count) sizes.push_back({VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, uniform_count});
	VkDescriptorPoolCreateInfo dpi{}; dpi.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO; dpi.maxSets = set_count; dpi.poolSizeCount = static_cast<uint32_t>(sizes.size()); dpi.pPoolSizes = sizes.data();
	check(vkCreateDescriptorPool(s.device, &dpi, nullptr, &s.descriptor_pool), "create descriptor pool");
	VkDescriptorSetAllocateInfo dsa{}; dsa.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO; dsa.descriptorPool = s.descriptor_pool; dsa.descriptorSetCount = set_count; dsa.pSetLayouts = s.layouts.data();
	std::array<VkDescriptorSet, 2> sets{}; check(vkAllocateDescriptorSets(s.device, &dsa, sets.data()), "allocate descriptor sets");
	std::vector<VkDescriptorBufferInfo> infos; infos.reserve(s.buffers.size());
	std::vector<VkWriteDescriptorSet> writes;
	for(auto& b : s.buffers){
		infos.push_back({b.buffer, 0, b.initial.size()});
		VkWriteDescriptorSet w{}; w.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET; w.dstSet = sets[b.set]; w.dstBinding = b.binding; w.dstArrayElement=b.element; w.descriptorCount = 1; w.descriptorType = b.type; w.pBufferInfo = &infos.back(); writes.push_back(w);
	}
	vkUpdateDescriptorSets(s.device, static_cast<uint32_t>(writes.size()), writes.data(), 0, nullptr);
	double init_ms = elapsed_ms(start); auto compile_start = clock_type::now();
	VkShaderModuleCreateInfo sm{}; sm.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO; sm.codeSize = shader_bytes.size(); sm.pCode = words.data();
	check(vkCreateShaderModule(s.device, &sm, nullptr, &s.shader), "create shader module");
	VkComputePipelineCreateInfo pc{}; pc.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO;
	pc.stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO; pc.stage.stage = VK_SHADER_STAGE_COMPUTE_BIT; pc.stage.module = s.shader; pc.stage.pName = argv[3]; pc.layout = s.pipeline_layout; pc.basePipelineIndex = -1;
	check(vkCreateComputePipelines(s.device, VK_NULL_HANDLE, 1, &pc, nullptr, &s.pipeline), "create compute pipeline");
	double compile_ms = elapsed_ms(compile_start);
	VkCommandPoolCreateInfo cpi{}; cpi.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO; cpi.queueFamilyIndex = family; cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
	check(vkCreateCommandPool(s.device, &cpi, nullptr, &s.command_pool), "create command pool");
	VkCommandBufferAllocateInfo ca{}; ca.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO; ca.commandPool = s.command_pool; ca.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY; ca.commandBufferCount = 1;
	VkCommandBuffer cmd; check(vkAllocateCommandBuffers(s.device, &ca, &cmd), "allocate command buffer");
	VkFenceCreateInfo fi{}; fi.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO; check(vkCreateFence(s.device, &fi, nullptr, &s.fence), "create fence");
	uint32_t valid_bits = q[family].timestampValidBits;
	if(valid_bits){ VkQueryPoolCreateInfo ti{}; ti.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO; ti.queryType = VK_QUERY_TYPE_TIMESTAMP; ti.queryCount = 2; check(vkCreateQueryPool(s.device, &ti, nullptr, &s.query_pool), "create timestamp pool"); }
	std::vector<double> gpu_ms, wall_ms; std::vector<bytes> first_output;
	for(uint32_t i=0; i<warmups+samples; ++i){
		for(auto& b : s.buffers){
			std::memcpy(b.mapped, b.initial.data(), b.initial.size());
			if(!b.coherent){
				VkMappedMemoryRange range{}; range.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE; range.memory=b.memory; range.offset=0; range.size=VK_WHOLE_SIZE;
				check(vkFlushMappedMemoryRanges(s.device, 1, &range), "flush host input");
			}
		}
		check(vkResetCommandBuffer(cmd, 0), "reset command buffer");
		VkCommandBufferBeginInfo begin{}; begin.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO; begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
		check(vkBeginCommandBuffer(cmd, &begin), "begin command buffer");
		VkMemoryBarrier pre{}; pre.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER; pre.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT; pre.dstAccessMask = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT | VK_ACCESS_UNIFORM_READ_BIT;
		vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 1, &pre, 0, nullptr, 0, nullptr);
		if(s.query_pool) vkCmdResetQueryPool(cmd, s.query_pool, 0, 2);
		vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, s.pipeline);
		vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, s.pipeline_layout, 0, set_count, sets.data(), 0, nullptr);
		if(s.query_pool) vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, s.query_pool, 0);
		vkCmdDispatch(cmd, groups, 1, 1);
		if(s.query_pool) vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, s.query_pool, 1);
		VkMemoryBarrier post{}; post.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER; post.srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT; post.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
		vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &post, 0, nullptr, 0, nullptr);
		check(vkEndCommandBuffer(cmd), "end command buffer");
		check(vkResetFences(s.device, 1, &s.fence), "reset fence");
		VkSubmitInfo submit{}; submit.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO; submit.commandBufferCount = 1; submit.pCommandBuffers = &cmd;
		auto dispatch_start = clock_type::now(); check(vkQueueSubmit(queue, 1, &submit, s.fence), "submit");
		VkResult waited = vkWaitForFences(s.device, 1, &s.fence, VK_TRUE, 10000000000ULL);
		if(waited != VK_SUCCESS){ std::cerr << "fence wait failed: " << waited << '\n'; std::cerr.flush(); std::_Exit(2); }
		double wall = elapsed_ms(dispatch_start);
		for(auto& b : s.buffers){
			if(!b.coherent){
				VkMappedMemoryRange range{}; range.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE; range.memory=b.memory; range.offset=0; range.size=VK_WHOLE_SIZE;
				check(vkInvalidateMappedMemoryRanges(s.device, 1, &range), "invalidate host output");
			}
		}
		if(i >= warmups) wall_ms.push_back(wall);
		if(i >= warmups && s.query_pool){
			uint64_t t[2]{}; check(vkGetQueryPoolResults(s.device, s.query_pool, 0, 2, sizeof(t), t, sizeof(uint64_t), VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT), "read timestamps");
			uint64_t mask = valid_bits >= 64 ? std::numeric_limits<uint64_t>::max() : ((1ULL << valid_bits)-1);
			gpu_ms.push_back(double((t[1]-t[0]) & mask) * props.limits.timestampPeriod / 1e6);
		}
		for(size_t j=0; j<s.buffers.size(); ++j){
			auto& b = s.buffers[j]; auto* p = static_cast<const uint8_t*>(b.mapped);
			if(i == 0) first_output.emplace_back(p, p+b.initial.size());
			else if(std::memcmp(first_output[j].data(), p, b.initial.size())) throw std::runtime_error("nondeterministic output across warmup or measured samples");
		}
	}
	for(size_t j=0; j<s.buffers.size(); ++j){
		const auto& b = s.buffers[j];
		std::ofstream f(out_dir / ((b.set ? "1-" : "")+std::to_string(b.binding)+(b.descriptor_array ? "_e"+std::to_string(b.element) : "")+".bin"), std::ios::binary);
		if(!f.write(reinterpret_cast<const char*>(first_output[j].data()), static_cast<std::streamsize>(first_output[j].size()))) throw std::runtime_error("cannot write output");
	}
	auto array = [](const std::vector<double>& values){ std::cout << '['; for(size_t i=0;i<values.size();++i){ if(i) std::cout << ','; std::cout << values[i]; } std::cout << ']'; };
	std::cout << std::setprecision(12) << "{\"runner_protocol\":3,\"backend\":\"vulkan\",\"device_info\":"; device_json(physical,index);
	std::cout << ",\"init_ms\":" << init_ms << ",\"compile_ms\":" << compile_ms << ",\"memory_class\":\"host_visible\",\"allocated_buffer_bytes\":" << allocated << ",\"dispatch_groups_x\":" << groups << ",\"timestamp_ms\":"; array(gpu_ms);
	std::cout << ",\"submit_wall_ms\":"; array(wall_ms);
	std::cout << ",\"buffer_memory_flags\":[";
	for(size_t i=0;i<s.buffers.size();++i){ if(i) std::cout << ','; std::cout << s.buffers[i].memory_flags; }
	std::cout << "]}\n";
}
int main(int argc, char** argv){
	std::cout << std::setprecision(12);
	try {
		if(argc < 2) throw std::runtime_error("usage: victory-vk-bench probe | run ...");
		instance_state instance;
		if(std::string(argv[1]) == "probe"){
			std::cout << "{\"devices\":[";
			for(uint32_t i=0;i<instance.devices.size();++i){ if(i) std::cout << ','; device_json(instance.devices[i], i); }
			std::cout << "]}\n";
		}else if(std::string(argv[1]) == "run") run(instance,argc,argv);
		else throw std::runtime_error("unknown command");
		return 0;
	}catch(const std::exception& e){ std::cerr << e.what() << '\n'; return 1; }
}
