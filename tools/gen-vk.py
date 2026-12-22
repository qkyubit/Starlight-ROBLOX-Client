#!/usr/bin/env python3
"""Generate runtime/src/metal/vk.rs (Vulkan FFI) from the system vulkan_core.h.

  tools/gen-vk.py > runtime/src/metal/vk.rs

Emits only the functions in FUNCS and the structs they (transitively) need plus EXTRA_STRUCTS, as #[repr(C)] Rust
structs with Default (zeroed; s_type filled in). Handles: dispatchable = usize, non-dispatchable = u64; enums and
32-bit flags = u32; 64-bit flags = u64. Functions load through vkGetInstanceProcAddr/vkGetDeviceProcAddr.
"""
import re
import sys

H = open('/usr/include/vulkan/vulkan_core.h').read()

FUNCS = '''
vkCreateInstance vkEnumeratePhysicalDevices vkGetPhysicalDeviceProperties vkGetPhysicalDeviceQueueFamilyProperties
vkGetPhysicalDeviceMemoryProperties vkGetPhysicalDeviceFeatures2 vkGetPhysicalDeviceFormatProperties vkCreateDevice
vkEnumerateDeviceExtensionProperties vkGetDeviceProcAddr vkGetPhysicalDeviceSurfaceCapabilitiesKHR
vkGetPhysicalDeviceSurfaceFormatsKHR vkGetPhysicalDeviceSurfacePresentModesKHR vkGetPhysicalDeviceSurfaceSupportKHR
vkDestroySurfaceKHR
vkGetDeviceQueue vkQueueSubmit2 vkQueueWaitIdle vkDeviceWaitIdle vkCreateCommandPool vkResetCommandPool
vkDestroyCommandPool vkAllocateCommandBuffers vkBeginCommandBuffer vkEndCommandBuffer vkAllocateMemory vkFreeMemory
vkMapMemory vkCreateBuffer vkDestroyBuffer vkGetBufferMemoryRequirements vkBindBufferMemory vkCreateImage
vkDestroyImage vkGetImageMemoryRequirements vkBindImageMemory vkCreateImageView vkDestroyImageView vkCreateSampler
vkDestroySampler vkCreateShaderModule vkDestroyShaderModule vkCreateDescriptorSetLayout vkDestroyDescriptorSetLayout
vkCreatePipelineLayout vkDestroyPipelineLayout vkCreateGraphicsPipelines vkCreateComputePipelines vkDestroyPipeline
vkCreateSemaphore vkDestroySemaphore vkWaitSemaphores vkGetSemaphoreCounterValue vkCreateQueryPool
vkDestroyQueryPool vkCreateSwapchainKHR vkDestroySwapchainKHR vkGetSwapchainImagesKHR vkAcquireNextImageKHR
vkQueuePresentKHR vkCopyMemoryToImageEXT vkTransitionImageLayoutEXT
vkCmdBeginRendering vkCmdEndRendering vkCmdBindPipeline vkCmdSetViewport vkCmdSetScissor vkCmdSetCullMode
vkCmdSetFrontFace vkCmdSetPrimitiveTopology vkCmdSetDepthTestEnable vkCmdSetDepthWriteEnable vkCmdSetDepthCompareOp
vkCmdSetStencilTestEnable vkCmdSetStencilOp vkCmdSetStencilCompareMask vkCmdSetStencilWriteMask
vkCmdSetStencilReference vkCmdSetDepthBias vkCmdSetDepthBiasEnable vkCmdSetDepthClampEnableEXT
vkCmdSetPolygonModeEXT vkCmdBindVertexBuffers vkCmdBindIndexBuffer vkCmdDraw vkCmdDrawIndexed vkCmdDispatch
vkCmdPushDescriptorSetKHR vkCmdPipelineBarrier2 vkCmdCopyBuffer vkCmdCopyBufferToImage vkCmdCopyImageToBuffer
vkCmdCopyImage vkCmdBlitImage vkCmdFillBuffer vkCmdUpdateBuffer vkCmdBeginQuery vkCmdEndQuery vkCmdResetQueryPool
vkCmdCopyQueryPoolResults vkCmdClearColorImage
vkCreateDescriptorPool vkResetDescriptorPool vkAllocateDescriptorSets vkUpdateDescriptorSets vkCmdBindDescriptorSets vkCmdPushConstants
'''.split()

EXTRA_STRUCTS = '''
VkPhysicalDeviceVulkan11Features VkPhysicalDeviceVulkan12Features VkPhysicalDeviceVulkan13Features
VkPhysicalDeviceExtendedDynamicState3FeaturesEXT VkPhysicalDeviceHostImageCopyFeaturesEXT
VkPhysicalDevicePushDescriptorPropertiesKHR VkSemaphoreTypeCreateInfo VkTimelineSemaphoreSubmitInfo
VkPipelineRenderingCreateInfo VkSemaphoreSubmitInfo VkCommandBufferSubmitInfo VkMemoryBarrier2
VkImageMemoryBarrier2 VkBufferMemoryBarrier2 VkDependencyInfo VkRenderingAttachmentInfo VkRenderingInfo
VkWriteDescriptorSet VkDescriptorImageInfo VkDescriptorBufferInfo VkPipelineShaderStageCreateInfo
VkPipelineVertexInputStateCreateInfo VkPipelineInputAssemblyStateCreateInfo VkPipelineViewportStateCreateInfo
VkPipelineRasterizationStateCreateInfo VkPipelineMultisampleStateCreateInfo VkPipelineDepthStencilStateCreateInfo
VkPipelineColorBlendStateCreateInfo VkPipelineDynamicStateCreateInfo VkSpecializationInfo
VkMemoryToImageCopyEXT VkCopyMemoryToImageInfoEXT VkHostImageLayoutTransitionInfoEXT VkPhysicalDeviceFeatures2
VkSamplerCustomBorderColorCreateInfoEXT VkPhysicalDeviceCustomBorderColorFeaturesEXT
VkPhysicalDeviceProperties2
'''.split()

SCALARS = {'uint32_t': 'u32', 'int32_t': 'i32', 'uint64_t': 'u64', 'int64_t': 'i64', 'size_t': 'usize', 'float': 'f32',
           'double': 'f64', 'uint8_t': 'u8', 'int8_t': 'i8', 'uint16_t': 'u16', 'int16_t': 'i16', 'char': 'c_char',
           'void': 'c_void', 'VkBool32': 'u32', 'VkDeviceSize': 'u64', 'VkDeviceAddress': 'u64',
           'VkSampleMask': 'u32', 'VkFlags': 'u32', 'VkFlags64': 'u64', 'int': 'i32'}
CONSTS = {k: v for k, v in re.findall(r'#define (VK_[A-Z0-9_]+)\s+(\d+)U?\b', H)}

dispatchable = set(re.findall(r'VK_DEFINE_HANDLE\((\w+)\)', H))
nondispatchable = set(re.findall(r'VK_DEFINE_NON_DISPATCHABLE_HANDLE\((\w+)\)', H))
flags64 = set(re.findall(r'typedef VkFlags64 (\w+);', H))
flags32 = set(re.findall(r'typedef VkFlags (\w+);', H))
enums = set(re.findall(r'typedef enum (\w+) \{', H))
aliases = dict((b, a) for a, b in re.findall(r'typedef (Vk\w+) (Vk\w+);', H))
structs = {}
for kind, name, body in re.findall(r'typedef (struct|union) (Vk\w+) \{(.*?)\} \2;', H, re.S):
    structs[name] = (kind, body)
protos = {}
for ret, name, args in re.findall(r'typedef (\w+[\s\*]*) \(VKAPI_PTR \*PFN_(vk\w+)\)\((.*?)\);', H, re.S):
    protos[name] = (ret.strip(), args)
# sType values from the XML registry (struct name → VK_STRUCTURE_TYPE_* enum), resolved through vulkan_core.h.
XML = open('/usr/share/vulkan/registry/vk.xml').read()
stypes = {}
for name, body in re.findall(r'<type category="struct" name="(Vk\w+)"(?![^>]*/>)[^>]*>(.*?)</type>', XML, re.S):
    m = re.search(r'values="(VK_STRUCTURE_TYPE_\w+)"', body)
    if m:
        stypes[name] = m.group(1)[len('VK_STRUCTURE_TYPE_'):]
for a, b in re.findall(r'<type category="struct" name="(Vk\w+)" alias="(Vk\w+)"', XML):
    if b in stypes:
        stypes.setdefault(a, stypes[b])


def canon(t):
    while t in aliases and t not in structs and t not in enums:
        t = aliases[t]
    return t


needed, order = set(), []


def rust_type(ctype, ptr, const):
    t = canon(ctype)
    if t in dispatchable:
        base = 'usize'
    elif t in nondispatchable:
        base = 'u64'
    elif t in flags64:
        base = 'u64'
    elif t in flags32 or t in enums or t.endswith('FlagBits') or t.endswith('FlagBits2'):
        base = 'u32' if not (t.endswith('FlagBits2') or t in flags64) else 'u64'
    elif t in SCALARS:
        base = SCALARS[t]
    elif t in structs:
        need(t)
        base = t[2:]
    elif t.startswith('PFN_'):
        return 'usize'
    else:
        base = 'usize /* ' + t + ' */'
    for i in range(ptr):
        base = ('*const ' if const and i == 0 else '*mut ') + base
    return base


def parse_member(line):
    line = line.strip().rstrip(';')
    if not line:
        return None
    const = 'const' in line.split('*')[0]
    line = line.replace('const', ' ').replace('struct ', ' ')
    arr = re.findall(r'\[(\w+)\]', line)
    line = re.sub(r'\[\w+\]', '', line)
    ptr = line.count('*')
    line = line.replace('*', ' ')
    parts = line.split()
    bits = None
    if ':' in parts[-1] or (len(parts) > 2 and parts[-2] == ':'):
        return ('BITFIELD', line)
    ctype, name = parts[-2], parts[-1]
    rt = rust_type(ctype, ptr, const)
    for a in reversed(arr):
        n = CONSTS.get(a, a)
        rt = f'[{rt}; {n}]'
    return name, rt


def snake(n):
    s = re.sub(r'([a-z0-9])([A-Z])', r'\1_\2', n).lower()
    return {'type': 'ty', 'flags': 'flags', 'loop': 'r#loop'}.get(s, s)


def need(name):
    if name in needed:
        return
    needed.add(name)
    kind, body = structs[name]
    for line in body.split(';'):
        if line.strip():
            parse_member(line + ';')
    order.append(name)


for f in FUNCS:
    ret, args = protos[f]
    for a in args.split(','):
        a = a.strip()
        if a and a != 'void':
            parse_member(a)
for s in EXTRA_STRUCTS:
    need(canon(s))

out = ['//! Vulkan FFI, generated by tools/gen-vk.py from vulkan_core.h (header %s). Do not edit by hand.'
       % re.search(r'VK_HEADER_VERSION (\d+)', H).group(1),
       '#![allow(dead_code, non_snake_case, clippy::all)]', 'use std::ffi::{c_char, c_void};', '']
for name in order:
    kind, body = structs[name]
    members = [m for m in (parse_member(l + ';') for l in body.split(';') if l.strip()) if m]
    if any(m[0] == 'BITFIELD' for m in members):
        # Only VkAccelerationStructureInstanceKHR-like structs use bitfields; none are needed here.
        sys.exit(f'bitfield in {name}')
    if kind == 'union':
        out.append('#[repr(C)]\n#[derive(Clone, Copy)]')
        out.append(f'pub union {name[2:]} {{')
        for n, t in members:
            out.append(f'    pub {snake(n)}: {t},')
        out.append('}')
        out.append(f'impl Default for {name[2:]} {{ fn default() -> Self {{ unsafe {{ std::mem::zeroed() }} }} }}')
    else:
        out.append('#[repr(C)]\n#[derive(Clone, Copy)]')
        out.append(f'pub struct {name[2:]} {{')
        for n, t in members:
            out.append(f'    pub {snake(n)}: {t},')
        out.append('}')
        st = stypes.get(name)
        if st and ('VK_STRUCTURE_TYPE_' + st) in H:
            val = re.search(r'VK_STRUCTURE_TYPE_%s = (\d+),' % st, H)
            if not val:
                ali = re.search(r'VK_STRUCTURE_TYPE_%s = (VK_STRUCTURE_TYPE_\w+),' % st, H)
                val = re.search(r'%s = (\d+),' % ali.group(1), H)
            out.append(f'impl Default for {name[2:]} {{ fn default() -> Self {{ let mut s: Self = unsafe {{ std::mem::zeroed() }}; s.s_type = {val.group(1)}; s }} }}')
        else:
            out.append(f'impl Default for {name[2:]} {{ fn default() -> Self {{ unsafe {{ std::mem::zeroed() }} }} }}')
    out.append('')

out.append('pub struct Fns {')
for f in FUNCS:
    ret, args = protos[f]
    params = []
    for a in args.split(','):
        a = a.strip()
        if a and a != 'void':
            n, t = parse_member(a)
            params.append(t)
    r = '' if ret == 'void' else ' -> ' + rust_type(ret.replace('*', '').strip(), ret.count('*'), False)
    out.append(f'    pub {snake(f[2:])}: Option<unsafe extern "C" fn({", ".join(params)}){r}>,')
out.append('}')
out.append('')
out.append('pub const NAMES: &[&str] = &[' + ', '.join(f'"{f}\\0"' for f in FUNCS) + '];')
out.append('''
impl Fns {
    /// Loads every function: `get(name)` returns the address or 0 (e.g. vkGetDeviceProcAddr per device).
    pub fn load(mut get: impl FnMut(&str) -> usize) -> Fns {
        let ptrs: Vec<usize> = NAMES.iter().map(|n| get(n)).collect();
        assert_eq!(std::mem::size_of::<Fns>(), ptrs.len() * 8);
        unsafe { std::ptr::read(ptrs.as_ptr() as *const Fns) }
    }
}''')
# Sizes from the C compiler, checked by a test, so a layout mistake fails `cargo test`.
import os, subprocess, tempfile
with tempfile.TemporaryDirectory() as d:
    src = os.path.join(d, 's.c')
    with open(src, 'w') as f:
        f.write('#include <stdio.h>\n#include <vulkan/vulkan_core.h>\nint main(void){\n')
        for name in order:
            f.write(f'printf("%zu %zu\\n", sizeof({name}), _Alignof({name}));\n')
        f.write('return 0;}\n')
    subprocess.check_call(['cc', '-o', os.path.join(d, 's'), src])
    sizes = subprocess.check_output([os.path.join(d, 's')]).decode().split('\n')
out.append('#[cfg(test)]\n#[test]\nfn layouts_match_c() {')
for name, line in zip(order, sizes):
    s, a = line.split()
    out.append(f'    assert_eq!((std::mem::size_of::<{name[2:]}>(), std::mem::align_of::<{name[2:]}>()), ({s}, {a}), "{name}");')
out.append('}')
print('\n'.join(out))
