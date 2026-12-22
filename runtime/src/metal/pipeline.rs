//! Render and compute pipeline states. Each pipeline gets one descriptor set layout covering the
//! bindings its shaders use (a push-descriptor layout unless it needs more than 32 descriptors) (air2spv numbers them per stage: buffers base+i, textures base+32+i, samplers
//! base+64+i; base 0 vertex/compute, 96 fragment). Everything Metal sets per encoder is dynamic state.

use super::format;
use super::gpu::{self, Gpu, call, gpu};
use super::objects::{self, Function, bag, function, new_of};
use super::vk::*;
use crate::objc::*;
use std::collections::HashMap;
use std::sync::Mutex;

pub struct Layout {
    pub set_layout: u64,
    pub layout: u64,
    /// (binding, VkDescriptorType)
    pub bindings: Vec<(u32, u32)>,
    /// Push descriptors; false when the layout exceeds the push limit (sets come from the command buffer's pools).
    pub push: bool,
}

/// maxPushDescriptors: 32 is the spec minimum and what NVIDIA reports.
const MAX_PUSH_DESCRIPTORS: usize = 32;
impl Drop for Layout {
    fn drop(&mut self) {
        let (s, l) = (self.set_layout, self.layout);
        gpu().retire(move |g| {
            call!(g.f, destroy_pipeline_layout(g.device, l, gpu::null()));
            call!(g.f, destroy_descriptor_set_layout(g.device, s, gpu::null()));
        });
    }
}

fn make_layout(g: &Gpu, fns: &[(&Function, u32)]) -> Layout {
    let mut bindings: Vec<(u32, u32)> = Vec::new();
    let mut infos: Vec<DescriptorSetLayoutBinding> = Vec::new();
    for &(f, stage_flags) in fns {
        for &(b, ty) in &f.bindings {
            bindings.push((b, ty));
            infos.push(DescriptorSetLayoutBinding { binding: b, descriptor_type: ty, descriptor_count: 1, stage_flags, ..Default::default() });
        }
    }
    let push = infos.len() <= MAX_PUSH_DESCRIPTORS;
    let ci = DescriptorSetLayoutCreateInfo { flags: push as u32, binding_count: infos.len() as u32, p_bindings: infos.as_ptr(), ..Default::default() };
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout))).unwrap();
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout))).unwrap();
    Layout { set_layout, layout, bindings, push }
}

pub fn module(g: &Gpu, words: &[u32]) -> u64 {
    let ci = ShaderModuleCreateInfo { code_size: words.len() * 4, p_code: words.as_ptr(), ..Default::default() };
    let mut m = 0;
    gpu::check("vkCreateShaderModule", call!(g.f, create_shader_module(g.device, &ci, gpu::null(), &mut m))).unwrap();
    m
}

pub struct RenderPipeline {
    pub pipeline: u64,
    pub layout: Layout,
    /// Metal vertex buffer indices the vertex descriptor reads (bound with vkCmdBindVertexBuffers).
    pub vertex_buffers: Vec<u32>,
    /// Draws the same objects' motion (`motion`); None for shaders that place no objects.
    pub motion: Option<std::sync::Arc<super::motion::Slot>>,
    /// The same for a blended (see-through) surface.
    pub see_through: Option<std::sync::Arc<super::motion::Slot>>,
    /// Where the instance number is in the vertex buffers (binding, offset, stride), if `motion` needs it.
    pub instance: Option<(u32, u32, u32)>,
}
impl Drop for RenderPipeline {
    fn drop(&mut self) {
        let p = self.pipeline;
        gpu().retire(move |g| call!(g.f, destroy_pipeline(g.device, p, gpu::null())));
    }
}

/// MTLColorWriteMask (A 1, B 2, G 4, R 8) → VkColorComponentFlags (R 1, G 2, B 4, A 8).
fn write_mask(m: u64) -> u32 {
    ((m >> 3) & 1 | ((m >> 2) & 1) << 1 | ((m >> 1) & 1) << 2 | (m & 1) << 3) as u32
}

pub extern "C" fn dev_new_render_pipeline(_: Id, _: Sel, desc: Id, error: *mut Id) -> Id {
    let t = std::time::Instant::now();
    let r = render_pipeline(desc);
    if objects::debug() {
        eprintln!("starlight-rt: Metal: render pipeline {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    }
    match r {
        Ok(p) => {
            let obj = new_of("StarlightMTLRenderPipelineState");
            set_state(obj, p);
            obj
        }
        Err(e) => {
            eprintln!("starlight-rt: Metal: render pipeline: {e}");
            if !error.is_null() {
                unsafe { *error = 0 };
            }
            0
        }
    }
}

fn render_pipeline(desc: Id) -> Result<RenderPipeline, String> {
    let g = gpu();
    let d = bag(desc);
    let vf = function(d.o("vertexFunction")).ok_or("no vertex function")?;
    let ff = function(d.o("fragmentFunction"));
    let mut fns = vec![(vf, 1u32)];
    if let Some(ff) = ff {
        fns.push((ff, 0x10));
    }
    let layout = make_layout(g, &fns);
    let vm = module(g, &vf.spirv);
    let fm = ff.map(|f| module(g, &f.spirv));
    let stages: Vec<PipelineShaderStageCreateInfo> = std::iter::once((1u32, vm))
        .chain(fm.map(|m| (0x10, m)))
        .map(|(stage, module)| PipelineShaderStageCreateInfo { stage, module, p_name: c"main0".as_ptr(), ..Default::default() })
        .collect();

    // Vertex input from the MTLVertexDescriptor.
    let vd = d.o("vertexDescriptor");
    let mut attrs = Vec::new();
    let mut vbufs: Vec<u32> = Vec::new();
    let mut vbinds = Vec::new();
    if vd != 0 {
        let attributes = objects::o(vd, "attributes");
        let layouts = objects::o(vd, "layouts");
        let n = if attributes != 0 { bag(attributes).items.len() } else { 0 };
        for i in 0..n {
            let a = objects::item(attributes, i);
            let fmt = objects::u(a, "format");
            if fmt == 0 {
                continue;
            }
            let Some(vk) = format::vertex(fmt) else { return Err(format!("vertex format {fmt}")) };
            let buffer = objects::u(a, "bufferIndex") as u32;
            attrs.push(VertexInputAttributeDescription { location: i as u32, binding: buffer, format: vk, offset: objects::u(a, "offset") as u32 });
            if !vbufs.contains(&buffer) {
                vbufs.push(buffer);
            }
        }
        for &b in &vbufs {
            let l = if layouts != 0 { objects::item(layouts, b as usize) } else { 0 };
            let step = if l == 0 { 1 } else { objects::u(l, "stepFunction") };
            vbinds.push(VertexInputBindingDescription {
                binding: b,
                stride: if l == 0 { 0 } else { objects::u(l, "stride") as u32 },
                input_rate: (step == 2) as u32, // PerInstance → instance rate; PerVertex and Constant (stride 0) → vertex
            });
        }
    }
    let vi = PipelineVertexInputStateCreateInfo {
        vertex_binding_description_count: vbinds.len() as u32,
        p_vertex_binding_descriptions: vbinds.as_ptr(),
        vertex_attribute_description_count: attrs.len() as u32,
        p_vertex_attribute_descriptions: attrs.as_ptr(),
        ..Default::default()
    };
    let topology = match d.u("inputPrimitiveTopology") {
        1 => 0, // point
        2 => 1, // line
        _ => 3, // triangle (and unspecified)
    };
    // Only for what may be scene geometry: a colour and a depth target.
    let ca = objects::o(desc, "colorAttachments");
    let blended = ca != 0 && objects::u(objects::item(ca, 0), "blendingEnabled") != 0;
    let scene = ff.filter(|_| d.u("depthAttachmentPixelFormat") != 0 && super::motion::wanted());
    let shader = scene.and_then(|_| super::shaders::variant(b'm', vf.hash));
    let motion = shader.as_ref().map(|s| super::motion::pipeline(s, None, &attrs, &vbinds, topology));
    let see_through = scene.filter(|_| blended).and_then(|f| {
        let (v, f) = (super::shaders::variant(b'o', vf.hash)?, super::shaders::variant(b'a', f.hash)?);
        Some(super::motion::pipeline(&v, Some(&f), &attrs, &vbinds, topology))
    });
    let instance = shader.filter(|s| s.needs_instance()).and_then(|_| attrs.iter().find(|a| a.location == 12))
        .map(|a| (a.binding, a.offset, vbinds.iter().find(|b| b.binding == a.binding).map_or(0, |b| b.stride)));
    let ia = PipelineInputAssemblyStateCreateInfo { topology, ..Default::default() };
    let vp = PipelineViewportStateCreateInfo { viewport_count: 1, scissor_count: 1, ..Default::default() };
    let rs = PipelineRasterizationStateCreateInfo {
        rasterizer_discard_enable: (d.u("rasterizationEnabled") == 0) as u32,
        line_width: 1.0,
        ..Default::default()
    };
    let samples = d.u("rasterSampleCount").max(d.u("sampleCount")).max(1) as u32;
    let ms = PipelineMultisampleStateCreateInfo {
        rasterization_samples: samples,
        alpha_to_coverage_enable: d.u("alphaToCoverageEnabled") as u32,
        alpha_to_one_enable: 0,
        ..Default::default()
    };
    let ds = PipelineDepthStencilStateCreateInfo { ..Default::default() };

    // Color attachments: contiguous up to the last one with a format.
    let count = if ca != 0 { bag(ca).items.len() } else { 0 };
    let mut formats = Vec::new();
    let mut blends = Vec::new();
    for i in 0..count {
        let a = objects::item(ca, i);
        let pf = objects::u(a, "pixelFormat");
        formats.push(format::pixel(pf).map_or(0, |f| f.0));
        let b = if a == 0 { None } else { Some(bag(a)) };
        blends.push(match b {
            Some(b) => PipelineColorBlendAttachmentState {
                blend_enable: b.u("blendingEnabled") as u32,
                src_color_blend_factor: format::blend_factor(b.u("sourceRGBBlendFactor")),
                dst_color_blend_factor: format::blend_factor(b.u("destinationRGBBlendFactor")),
                color_blend_op: format::blend_op(b.u("rgbBlendOperation")),
                src_alpha_blend_factor: format::blend_factor(b.u("sourceAlphaBlendFactor")),
                dst_alpha_blend_factor: format::blend_factor(b.u("destinationAlphaBlendFactor")),
                alpha_blend_op: format::blend_op(b.u("alphaBlendOperation")),
                color_write_mask: if pf == 0 { 0 } else { write_mask(b.u("writeMask")) },
            },
            None => PipelineColorBlendAttachmentState { ..Default::default() },
        });
    }
    while formats.last() == Some(&0) {
        formats.pop();
        blends.pop();
    }
    let cb = PipelineColorBlendStateCreateInfo { attachment_count: blends.len() as u32, p_attachments: blends.as_ptr(), ..Default::default() };
    let mut dynamic = vec![0u32, 1, 3, 6, 7, 8, 1000267000, 1000267001, 1000267002, 1000267006, 1000267007, 1000267008,
                           1000267010, 1000267011, 1000377002];
    if g.eds3 {
        dynamic.extend([1000455003, 1000455004]); // depth clamp, polygon mode
    }
    let dy = PipelineDynamicStateCreateInfo { dynamic_state_count: dynamic.len() as u32, p_dynamic_states: dynamic.as_ptr(), ..Default::default() };
    let depth_format = format::pixel(d.u("depthAttachmentPixelFormat")).map_or(0, |f| f.0);
    let stencil_format = format::pixel(d.u("stencilAttachmentPixelFormat")).map_or(0, |f| f.0);
    let rendering = PipelineRenderingCreateInfo {
        color_attachment_count: formats.len() as u32,
        p_color_attachment_formats: formats.as_ptr(),
        depth_attachment_format: depth_format,
        stencil_attachment_format: stencil_format,
        ..Default::default()
    };
    let ci = GraphicsPipelineCreateInfo {
        p_next: gpu::void(&rendering),
        stage_count: stages.len() as u32,
        p_stages: stages.as_ptr(),
        p_vertex_input_state: &vi,
        p_input_assembly_state: &ia,
        p_viewport_state: &vp,
        p_rasterization_state: &rs,
        p_multisample_state: &ms,
        p_depth_stencil_state: &ds,
        p_color_blend_state: &cb,
        p_dynamic_state: &dy,
        layout: layout.layout,
        ..Default::default()
    };
    let mut pipeline = 0;
    let r = call!(g.f, create_graphics_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut pipeline));
    call!(g.f, destroy_shader_module(g.device, vm, gpu::null()));
    if let Some(fm) = fm {
        call!(g.f, destroy_shader_module(g.device, fm, gpu::null()));
    }
    gpu::check("vkCreateGraphicsPipelines", r)?;
    Ok(RenderPipeline { pipeline, layout, vertex_buffers: vbufs, motion, see_through, instance })
}

pub struct ComputePipeline {
    pub function: Function,
    pub layout: Layout,
    /// One VkPipeline per threadgroup size (Metal gives it at dispatch; SPIR-V needs it in LocalSize).
    pub variants: Mutex<HashMap<[u32; 3], u64>>,
}
impl Drop for ComputePipeline {
    fn drop(&mut self) {
        let ps: Vec<u64> = self.variants.lock().unwrap().values().copied().collect();
        gpu().retire(move |g| {
            for p in ps {
                call!(g.f, destroy_pipeline(g.device, p, gpu::null()));
            }
        });
    }
}

impl ComputePipeline {
    pub fn variant(&self, size: [u32; 3]) -> u64 {
        let mut v = self.variants.lock().unwrap();
        if let Some(&p) = v.get(&size) {
            return p;
        }
        let _t = objects::slow("compute pipeline");
        let g = gpu();
        let mut words = (*self.function.spirv).clone();
        // OpExecutionMode %entry LocalSize x y z: opcode 16, mode 17.
        let mut i = 5;
        while i < words.len() {
            let (op, len) = (words[i] & 0xffff, (words[i] >> 16) as usize);
            if op == 16 && words.get(i + 2) == Some(&17) {
                words[i + 3..i + 6].copy_from_slice(&size);
            }
            i += len.max(1);
        }
        let m = module(g, &words);
        let stage = PipelineShaderStageCreateInfo { stage: 0x20, module: m, p_name: c"main0".as_ptr(), ..Default::default() };
        let ci = ComputePipelineCreateInfo { stage, layout: self.layout.layout, ..Default::default() };
        let mut p = 0;
        let r = call!(g.f, create_compute_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut p));
        call!(g.f, destroy_shader_module(g.device, m, gpu::null()));
        gpu::check("vkCreateComputePipelines", r).unwrap();
        v.insert(size, p);
        p
    }
}

pub extern "C" fn dev_new_compute_pipeline(_: Id, _: Sel, function_obj: Id, _error: *mut Id) -> Id {
    let Some(f) = function(function_obj) else { return 0 };
    let layout = make_layout(gpu(), &[(f, 0x20)]);
    let obj = new_of("StarlightMTLComputePipelineState");
    set_state(obj, ComputePipeline { function: f.clone(), layout, variants: Mutex::new(HashMap::new()) });
    obj
}

extern "C" fn cp_max_threads(_: Id, _: Sel) -> u64 {
    1024
}
extern "C" fn cp_width(_: Id, _: Sel) -> u64 {
    32
}
extern "C" fn zero(_: Id, _: Sel) -> u64 {
    0
}

pub fn register_classes() {
    let object = class_named("NSObject");
    macro_rules! m { ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] }; }
    define_class("StarlightMTLRenderPipelineState", object, 8, m! { "label" => zero, "device" => super::device_imp }, &[]);
    define_class("StarlightMTLComputePipelineState", object, 8, m! {
        "maxTotalThreadsPerThreadgroup" => cp_max_threads, "threadExecutionWidth" => cp_width,
        "staticThreadgroupMemoryLength" => zero, "label" => zero, "device" => super::device_imp,
    }, &[]);
}
