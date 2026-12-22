//! Composites `crate::overlay` over a swapchain image before present: one alpha-blended textured quad per element,
//! recorded into the presenting command buffer. Costs nothing when the overlay is empty.

use super::encode;
use super::gpu::{self, Gpu, call};
use super::objects::{self, Region, new_of, texture};
use super::vk::*;
use crate::objc::*;
use std::collections::HashMap;
use std::sync::Mutex;

struct Pipeline {
    pipeline: u64,
    layout: u64,
}

struct Resources {
    /// Per swapchain format.
    pipelines: HashMap<u32, Pipeline>,
    layout: u64,
    sampler: u64,
    /// The uploaded elements per slot: (generation, MTLTexture).
    textures: [Option<(u64, Id)>; crate::overlay::SLOTS],
}

static RES: Mutex<Option<Resources>> = Mutex::new(None);

const VERT: &str = "#version 450
layout(push_constant) uniform P { vec4 rect; float opacity; } p;
layout(location=0) out vec2 uv;
void main() { vec2 c = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1); uv = c; gl_Position = vec4(mix(p.rect.xy, p.rect.zw, c), 0.0, 1.0); }
";
const FRAG: &str = "#version 450
layout(push_constant) uniform P { vec4 rect; float opacity; } p;
layout(set=0, binding=0) uniform sampler2D t;
layout(location=0) in vec2 uv;
layout(location=0) out vec4 o;
void main() { o = texture(t, uv) * p.opacity; }
";

fn resources(g: &Gpu) -> Option<Resources> {
    let binding = DescriptorSetLayoutBinding { binding: 0, descriptor_type: 1, descriptor_count: 1, stage_flags: 0x10, ..Default::default() };
    let ci = DescriptorSetLayoutCreateInfo { flags: 1, binding_count: 1, p_bindings: &binding, ..Default::default() }; // push descriptor
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout))).ok()?;
    let range = PushConstantRange { stage_flags: 0x1 | 0x10, offset: 0, size: 20 };
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, push_constant_range_count: 1, p_push_constant_ranges: &range, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout))).ok()?;
    let sci = SamplerCreateInfo { address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, max_lod: 0.0, ..Default::default() }; // nearest, clamp to edge
    let mut sampler = 0;
    gpu::check("vkCreateSampler", call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut sampler))).ok()?;
    Some(Resources { pipelines: HashMap::new(), layout, sampler, textures: [const { None }; crate::overlay::SLOTS] })
}

fn pipeline(g: &Gpu, layout: u64, format: u32) -> Option<Pipeline> {
    let vs = super::shaders::glsl("overlay", "vert", VERT)?;
    let fs = super::shaders::glsl("overlay", "frag", FRAG)?;
    let module = |words: &[u32]| {
        let ci = ShaderModuleCreateInfo { code_size: words.len() * 4, p_code: words.as_ptr(), ..Default::default() };
        let mut m = 0;
        call!(g.f, create_shader_module(g.device, &ci, gpu::null(), &mut m));
        m
    };
    let (vm, fm) = (module(&vs), module(&fs));
    let stages = [
        PipelineShaderStageCreateInfo { stage: 0x1, module: vm, p_name: c"main".as_ptr(), ..Default::default() },
        PipelineShaderStageCreateInfo { stage: 0x10, module: fm, p_name: c"main".as_ptr(), ..Default::default() },
    ];
    let vi = PipelineVertexInputStateCreateInfo { ..Default::default() };
    let ia = PipelineInputAssemblyStateCreateInfo { topology: 4, ..Default::default() }; // triangle strip
    let vp = PipelineViewportStateCreateInfo { viewport_count: 1, scissor_count: 1, ..Default::default() };
    let rs = PipelineRasterizationStateCreateInfo { line_width: 1.0, ..Default::default() };
    let ms = PipelineMultisampleStateCreateInfo { rasterization_samples: 1, ..Default::default() };
    let ds = PipelineDepthStencilStateCreateInfo { ..Default::default() };
    // Premultiplied alpha: ONE, ONE_MINUS_SRC_ALPHA.
    let blend = PipelineColorBlendAttachmentState { blend_enable: 1, src_color_blend_factor: 1, dst_color_blend_factor: 7, color_blend_op: 0,
                                                    src_alpha_blend_factor: 1, dst_alpha_blend_factor: 7, alpha_blend_op: 0, color_write_mask: 0xf };
    let cb = PipelineColorBlendStateCreateInfo { attachment_count: 1, p_attachments: &blend, ..Default::default() };
    let dynamic = [0u32, 1]; // viewport, scissor
    let dy = PipelineDynamicStateCreateInfo { dynamic_state_count: 2, p_dynamic_states: dynamic.as_ptr(), ..Default::default() };
    let rendering = PipelineRenderingCreateInfo { color_attachment_count: 1, p_color_attachment_formats: &format, ..Default::default() };
    let ci = GraphicsPipelineCreateInfo {
        p_next: gpu::void(&rendering),
        stage_count: 2,
        p_stages: stages.as_ptr(),
        p_vertex_input_state: &vi,
        p_input_assembly_state: &ia,
        p_viewport_state: &vp,
        p_rasterization_state: &rs,
        p_multisample_state: &ms,
        p_depth_stencil_state: &ds,
        p_color_blend_state: &cb,
        p_dynamic_state: &dy,
        layout,
        ..Default::default()
    };
    let mut p = 0;
    let r = call!(g.f, create_graphics_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut p));
    call!(g.f, destroy_shader_module(g.device, vm, gpu::null()));
    call!(g.f, destroy_shader_module(g.device, fm, gpu::null()));
    gpu::check("vkCreateGraphicsPipelines (overlay)", r).ok()?;
    Some(Pipeline { pipeline: p, layout })
}

/// A BGRA8 MTLTexture holding the element's pixels, made through our own Metal path.
fn upload(img: &crate::overlay::Image) -> Id {
    let desc = new_of("MTLTextureDescriptor");
    let b = objects::bag(desc);
    for (k, v) in [("pixelFormat", 80u64), ("width", img.w as u64), ("height", img.h as u64), ("usage", 1)] {
        b.vals.insert(k.into(), v);
    }
    let tex = objects::dev_new_texture(0, 0, desc);
    release(desc);
    if let Some(t) = texture(tex) {
        fill(t, img);
    }
    tex
}
fn fill(t: &objects::Texture, img: &crate::overlay::Image) {
    let r = Region { x: 0, y: 0, z: 0, w: img.w as u64, h: img.h as u64, d: 1 };
    encode::upload(gpu::gpu(), t, r, 0, 0, img.pixels.as_ptr(), img.w as u64 * 4, 0);
}

/// Page textures the GPU is done with, and how many pages have left the screen. A web page brings new pixels up to 60
/// times a second; making a full-screen texture for each took longer than filling it.
static SPARE: Mutex<(Vec<Id>, u64)> = Mutex::new((Vec::new(), 0));

fn recycle(tex: Id) {
    let page = SPARE.lock().unwrap().1;
    gpu::gpu().retire(move |_| {
        let mut spare = SPARE.lock().unwrap();
        if spare.1 == page {
            spare.0.push(tex);
        } else {
            drop(spare);
            release(tex);
        }
    });
}
/// A page texture holding `img`'s pixels.
fn upload_page(img: &crate::overlay::Image) -> Id {
    while let Some(tex) = { SPARE.lock().unwrap().0.pop() } {
        if let Some(t) = texture(tex).filter(|t| (t.width, t.height) == (img.w, img.h)) {
            fill(t, img);
            return tex;
        }
        release(tex); // another size: the window changed
    }
    upload(img)
}

/// Frees the texture of an element that left the screen.
pub fn forget(slot: usize) {
    if let Some(res) = RES.lock().unwrap().as_mut()
        && let Some((_, texture)) = res.textures[slot].take()
    {
        release(texture); // freed once the GPU is done with it
    }
    if slot == crate::overlay::WEB {
        let spare = {
            let mut s = SPARE.lock().unwrap();
            s.1 += 1;
            std::mem::take(&mut s.0)
        };
        spare.into_iter().for_each(|t| release(t));
    }
}

/// Draws the overlay into `view` (a swapchain image in GENERAL layout, `w`×`h`, Vulkan format `format`).
pub fn draw(g: &Gpu, cmd: usize, view: u64, format: u32, w: u32, h: u32) {
    let elements = crate::overlay::current(w, h);
    if elements.is_empty() {
        return;
    }
    let mut guard = RES.lock().unwrap();
    if guard.is_none() {
        *guard = resources(g);
    }
    let Some(res) = guard.as_mut() else { return };
    if !res.pipelines.contains_key(&format) {
        let Some(p) = pipeline(g, res.layout, format) else { return };
        res.pipelines.insert(format, p);
    }
    for (img, _) in &elements {
        let slot = &mut res.textures[img.slot];
        if slot.as_ref().is_none_or(|t| t.0 != img.generation) {
            let old = slot.take();
            if img.slot == crate::overlay::WEB {
                let start = std::time::Instant::now();
                *slot = Some((img.generation, upload_page(img)));
                if let Some((_, old)) = old {
                    recycle(old);
                }
                crate::overlay::lag::uploaded(start);
            } else {
                *slot = Some((img.generation, upload(img)));
                if let Some((_, old)) = old {
                    release(old); // freed once the GPU is done with it
                }
            }
        }
    }
    let p = &res.pipelines[&format];

    encode::global_barrier(g, cmd); // after Roblox's last writes to the image
    let attachment = RenderingAttachmentInfo { image_view: view, image_layout: 1, load_op: 0, store_op: 0, ..Default::default() };
    let area = Rect2D { offset: Offset2D { x: 0, y: 0 }, extent: Extent2D { width: w, height: h } };
    let ri = RenderingInfo { render_area: area, layer_count: 1, color_attachment_count: 1, p_color_attachments: &attachment, ..Default::default() };
    call!(g.f, cmd_begin_rendering(cmd, &ri));
    call!(g.f, cmd_bind_pipeline(cmd, 0, p.pipeline));
    let viewport = Viewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 };
    call!(g.f, cmd_set_viewport(cmd, 0, 1, &viewport));
    call!(g.f, cmd_set_scissor(cmd, 0, 1, &area));
    for (img, opacity) in &elements {
        let Some(tex) = res.textures[img.slot].as_ref().and_then(|t| texture(t.1)) else { continue };
        let ii = DescriptorImageInfo { sampler: res.sampler, image_view: tex.view, image_layout: 1 };
        let write = WriteDescriptorSet { dst_binding: 0, descriptor_count: 1, descriptor_type: 1, p_image_info: &ii, ..Default::default() };
        call!(g.f, cmd_push_descriptor_set_khr(cmd, 0, p.layout, 0, 1, &write));
        let (fw, fh) = (w as f32, h as f32);
        let rect = [
            2.0 * img.x as f32 / fw - 1.0,
            2.0 * img.y as f32 / fh - 1.0,
            2.0 * (img.x + img.w as i32) as f32 / fw - 1.0,
            2.0 * (img.y + img.h as i32) as f32 / fh - 1.0,
            *opacity,
        ];
        call!(g.f, cmd_push_constants(cmd, p.layout, 0x1 | 0x10, 0, 20, rect.as_ptr().cast()));
        call!(g.f, cmd_draw(cmd, 4, 1, 0, 0));
    }
    call!(g.f, cmd_end_rendering(cmd));
}
