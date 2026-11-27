//! Metal renderer.
//!
//! Draws the same scenes as the CPU rasteriser, on the GPU: one multisampled
//! colour pass (solid geometry, then see-through geometry blended over it)
//! and one object-id pass for picking. Geometry is uploaded once per scene,
//! so moving the camera costs a draw call rather than a re-rasterisation.
//!
//! GPUI has no hook for drawing custom Metal content into its own frame, so
//! the result is read back and handed to GPUI as an image. On Apple silicon
//! that read is a copy within unified memory.

use crate::scene::{Scene, Tri};
use crate::{Camera, Frame, RenderOptions, cross, norm, sub};
use metal::*;

const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct VIn {
    float3 pos [[attribute(0)]];
    float3 normal [[attribute(1)]];
    float4 color [[attribute(2)]];
    uint id [[attribute(3)]];
};

struct Uniforms {
    float4x4 mvp;
    float4 light;
};

struct VOut {
    float4 position [[position]];
    float4 color;
    uint id [[flat]];
};

vertex VOut vs(VIn in [[stage_in]], constant Uniforms& u [[buffer(1)]]) {
    VOut o;
    o.position = u.mvp * float4(in.pos, 1.0);
    // A zero normal marks geometry that is drawn at its flat colour.
    float k = 1.0;
    if (dot(in.normal, in.normal) > 0.0) {
        k = 0.42 + 0.58 * abs(dot(normalize(in.normal), u.light.xyz));
    }
    o.color = float4(in.color.rgb * k, in.color.a);
    o.id = in.id;
    return o;
}

fragment float4 fs_color(VOut in [[stage_in]]) {
    return in.color;
}

fragment uint fs_id(VOut in [[stage_in]]) {
    return in.id;
}

// Selection and hover: tint the object and trace its silhouette.
struct Post {
    float4 accent;
    uint sel_id;
    uint sel_comp;
    uint hov_id;
    uint hov_comp;
};

struct PostOut {
    float4 position [[position]];
};

vertex PostOut vs_post(uint vid [[vertex_id]]) {
    PostOut o;
    float2 p = float2((vid << 1) & 2, vid & 2);
    o.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return o;
}

// Selecting a component also lights its pads (kind 3, component in the upper bits).
static bool hit(uint id, uint want, uint comp) {
    if (id == want) return true;
    return comp != 0xffffffffu && (id >> 28) == 3u && ((id & 0x0fffffffu) >> 14) == comp;
}

static float3 mark(float3 c, uint id, int2 px, int2 size, texture2d<uint> ids, uint want, uint comp, float3 tint, float strength, int reach) {
    if (want == 0xffffffffu) return c;
    if (hit(id, want, comp)) return mix(c, tint, strength);
    for (int dy = -reach; dy <= reach; dy++) {
        for (int dx = -reach; dx <= reach; dx++) {
            int2 q = clamp(px + int2(dx, dy), int2(0), size - 1);
            if (hit(ids.read(uint2(q)).r, want, comp)) return tint;
        }
    }
    return c;
}

fragment float4 fs_post(PostOut in [[stage_in]], texture2d<float> color [[texture(0)]], texture2d<uint> ids [[texture(1)]], constant Post& p [[buffer(0)]]) {
    int2 px = int2(in.position.xy);
    int2 size = int2(color.get_width(), color.get_height());
    float4 c = color.read(uint2(px));
    uint id = ids.read(uint2(px)).r;
    c.rgb = mark(c.rgb, id, px, size, ids, p.hov_id, p.hov_comp, float3(1.0), 0.10, 1);
    c.rgb = mark(c.rgb, id, px, size, ids, p.sel_id, p.sel_comp, p.accent.rgb, 0.30, 2);
    return c;
}
"#;

#[repr(C)]
#[derive(Copy, Clone)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
    color: [u8; 4],
    id: u32,
}

#[repr(C)]
struct Uniforms {
    mvp: [[f32; 4]; 4],
    light: [f32; 4],
}

#[repr(C)]
struct Post {
    accent: [f32; 4],
    sel_id: u32,
    sel_comp: u32,
    hov_id: u32,
    hov_comp: u32,
}

/// The id to match and, for a component, its index so its pads match too.
fn target(pick: crate::Pick) -> (u32, u32) {
    match pick {
        crate::Pick::None | crate::Pick::Board => (u32::MAX, u32::MAX),
        crate::Pick::Component(c) => (pick.encode(), c as u32),
        other => (other.encode(), u32::MAX),
    }
}

/// One uploaded batch of triangles: solid ones first, see-through ones after.
struct Batch {
    buffer: Option<Buffer>,
    solid: u64,
    clear: u64,
}

impl Batch {
    fn empty() -> Batch {
        Batch { buffer: None, solid: 0, clear: 0 }
    }

    fn upload(device: &Device, tris: &[Tri]) -> Batch {
        let mut verts: Vec<Vertex> = Vec::with_capacity(tris.len() * 3);
        let vertices = |t: &Tri| {
            let normal = if t.lit { norm(cross(sub(t.p[1], t.p[0]), sub(t.p[2], t.p[0]))) } else { [0.0; 3] };
            t.p.map(|pos| Vertex { pos, normal, color: [t.color[0], t.color[1], t.color[2], t.alpha], id: t.id })
        };
        verts.extend(tris.iter().filter(|t| t.alpha == 255).flat_map(vertices));
        let solid = verts.len() as u64;
        verts.extend(tris.iter().filter(|t| t.alpha < 255).flat_map(vertices));
        let clear = verts.len() as u64 - solid;
        if verts.is_empty() {
            return Batch::empty();
        }
        let bytes = (verts.len() * std::mem::size_of::<Vertex>()) as u64;
        let buffer = device.new_buffer_with_data(verts.as_ptr().cast(), bytes, MTLResourceOptions::StorageModeShared);
        Batch { buffer: Some(buffer), solid, clear }
    }
}

struct Targets {
    w: usize,
    h: usize,
    color_msaa: Texture,
    color: Texture,
    /// Colour with selection and hover drawn in; this is what is read back.
    shown: Texture,
    depth_msaa: Texture,
    ids: Texture,
    depth: Texture,
}

pub struct GpuRenderer {
    device: Device,
    queue: CommandQueue,
    solid: RenderPipelineState,
    clear: RenderPipelineState,
    id: RenderPipelineState,
    post: RenderPipelineState,
    depth_write: DepthStencilState,
    depth_test: DepthStencilState,
    targets: Option<Targets>,
    scene: Batch,
    overlay: Batch,
    /// Textures the CPU can read directly; otherwise they are synchronised first.
    shared: bool,
}

const SAMPLES: u64 = 4;

impl GpuRenderer {
    /// `None` when the machine has no Metal device, or the shaders fail to build.
    pub fn new() -> Option<GpuRenderer> {
        let device = Device::system_default()?;
        let library = device.new_library_with_source(SHADER, &CompileOptions::new()).ok()?;
        let vs = library.get_function("vs", None).ok()?;
        let fs_color = library.get_function("fs_color", None).ok()?;
        let fs_id = library.get_function("fs_id", None).ok()?;

        let layout = VertexDescriptor::new();
        for (i, (format, offset)) in [(MTLVertexFormat::Float3, 0), (MTLVertexFormat::Float3, 12), (MTLVertexFormat::UChar4Normalized, 24), (MTLVertexFormat::UInt, 28)].into_iter().enumerate() {
            let a = layout.attributes().object_at(i as u64)?;
            a.set_format(format);
            a.set_offset(offset);
            a.set_buffer_index(0);
        }
        layout.layouts().object_at(0)?.set_stride(std::mem::size_of::<Vertex>() as u64);

        let pipeline = |fragment: &Function, format: MTLPixelFormat, samples: u64, blend: bool| -> Option<RenderPipelineState> {
            let d = RenderPipelineDescriptor::new();
            d.set_vertex_function(Some(&vs));
            d.set_fragment_function(Some(fragment));
            d.set_vertex_descriptor(Some(layout));
            d.set_sample_count(samples);
            d.set_depth_attachment_pixel_format(MTLPixelFormat::Depth32Float);
            let c = d.color_attachments().object_at(0)?;
            c.set_pixel_format(format);
            if blend {
                c.set_blending_enabled(true);
                c.set_source_rgb_blend_factor(MTLBlendFactor::SourceAlpha);
                c.set_destination_rgb_blend_factor(MTLBlendFactor::OneMinusSourceAlpha);
                c.set_source_alpha_blend_factor(MTLBlendFactor::One);
                c.set_destination_alpha_blend_factor(MTLBlendFactor::One);
            }
            device.new_render_pipeline_state(&d).ok()
        };
        let solid = pipeline(&fs_color, MTLPixelFormat::BGRA8Unorm, SAMPLES, false)?;
        let clear = pipeline(&fs_color, MTLPixelFormat::BGRA8Unorm, SAMPLES, true)?;
        let id = pipeline(&fs_id, MTLPixelFormat::R32Uint, 1, false)?;
        let post = {
            let d = RenderPipelineDescriptor::new();
            let (v, f) = (library.get_function("vs_post", None).ok()?, library.get_function("fs_post", None).ok()?);
            d.set_vertex_function(Some(&v));
            d.set_fragment_function(Some(&f));
            d.color_attachments().object_at(0)?.set_pixel_format(MTLPixelFormat::BGRA8Unorm);
            device.new_render_pipeline_state(&d).ok()?
        };

        // Depth is stored reversed (near is 1), which keeps thin stacked layers apart.
        let depth = |write: bool| {
            let d = DepthStencilDescriptor::new();
            d.set_depth_compare_function(MTLCompareFunction::Greater);
            d.set_depth_write_enabled(write);
            device.new_depth_stencil_state(&d)
        };
        let shared = device.has_unified_memory();
        Some(GpuRenderer { queue: device.new_command_queue(), solid, clear, id, post, depth_write: depth(true), depth_test: depth(false), targets: None, scene: Batch::empty(), overlay: Batch::empty(), shared, device })
    }

    /// Upload the scene. Call when it changes, not every frame.
    pub fn set_scene(&mut self, scene: &Scene) {
        self.scene = Batch::upload(&self.device, &scene.tris);
    }

    /// Upload geometry that changes often (wires being dragged), kept apart
    /// from the scene so the scene does not have to be uploaded again.
    pub fn set_overlay(&mut self, scene: &Scene) {
        self.overlay = Batch::upload(&self.device, &scene.tris);
    }

    fn targets(&mut self, w: usize, h: usize) -> &Targets {
        if self.targets.as_ref().is_none_or(|t| t.w != w || t.h != h) {
            let readable = if self.shared { MTLStorageMode::Shared } else { MTLStorageMode::Managed };
            let make = |format: MTLPixelFormat, samples: u64, storage: MTLStorageMode| {
                let d = TextureDescriptor::new();
                d.set_pixel_format(format);
                d.set_width(w as u64);
                d.set_height(h as u64);
                d.set_usage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
                d.set_storage_mode(storage);
                if samples > 1 {
                    d.set_texture_type(MTLTextureType::D2Multisample);
                    d.set_sample_count(samples);
                }
                self.device.new_texture(&d)
            };
            self.targets = Some(Targets {
                w,
                h,
                color_msaa: make(MTLPixelFormat::BGRA8Unorm, SAMPLES, MTLStorageMode::Private),
                color: make(MTLPixelFormat::BGRA8Unorm, 1, MTLStorageMode::Private),
                shown: make(MTLPixelFormat::BGRA8Unorm, 1, readable),
                depth_msaa: make(MTLPixelFormat::Depth32Float, SAMPLES, MTLStorageMode::Private),
                ids: make(MTLPixelFormat::R32Uint, 1, readable),
                depth: make(MTLPixelFormat::Depth32Float, 1, MTLStorageMode::Private),
            });
        }
        self.targets.as_ref().unwrap()
    }

    /// Draw the uploaded scene and overlay. The frame's colour bytes are BGRA.
    pub fn render(&mut self, cam: &Camera, w: usize, h: usize, opts: &RenderOptions) -> Frame {
        let (w, h) = (w.max(1), h.max(1));
        objc::rc::autoreleasepool(|| {
            let uniforms = Uniforms { mvp: cam.matrix(w as f32, h as f32), light: { let l = norm([0.35, -0.45, 0.82]); [l[0], l[1], l[2], 0.0] } };
            let shared = self.shared;
            self.targets(w, h);
            let t = self.targets.as_ref().unwrap();
            let cmd = self.queue.new_command_buffer();
            let bg = opts.background;

            let draw = |enc: &RenderCommandEncoderRef, batch: &Batch, first: u64, count: u64| {
                if let (Some(buffer), true) = (&batch.buffer, count > 0) {
                    enc.set_vertex_buffer(0, Some(buffer), 0);
                    enc.draw_primitives(MTLPrimitiveType::Triangle, first, count);
                }
            };
            let bind = |enc: &RenderCommandEncoderRef| {
                enc.set_vertex_bytes(1, std::mem::size_of::<Uniforms>() as u64, (&uniforms as *const Uniforms).cast());
            };

            // Colour: solid geometry, then see-through geometry blended over it.
            let pass = RenderPassDescriptor::new();
            let c = pass.color_attachments().object_at(0).unwrap();
            c.set_texture(Some(&t.color_msaa));
            c.set_resolve_texture(Some(&t.color));
            c.set_load_action(MTLLoadAction::Clear);
            c.set_store_action(MTLStoreAction::MultisampleResolve);
            c.set_clear_color(MTLClearColor::new(bg[0] as f64 / 255.0, bg[1] as f64 / 255.0, bg[2] as f64 / 255.0, 1.0));
            let d = pass.depth_attachment().unwrap();
            d.set_texture(Some(&t.depth_msaa));
            d.set_load_action(MTLLoadAction::Clear);
            d.set_store_action(MTLStoreAction::DontCare);
            d.set_clear_depth(0.0);
            let enc = cmd.new_render_command_encoder(pass);
            bind(enc);
            enc.set_render_pipeline_state(&self.solid);
            enc.set_depth_stencil_state(&self.depth_write);
            draw(enc, &self.scene, 0, self.scene.solid);
            draw(enc, &self.overlay, 0, self.overlay.solid);
            enc.set_render_pipeline_state(&self.clear);
            enc.set_depth_stencil_state(&self.depth_test);
            draw(enc, &self.scene, self.scene.solid, self.scene.clear);
            draw(enc, &self.overlay, self.overlay.solid, self.overlay.clear);
            enc.end_encoding();

            // Object ids: solid geometry only, so what is behind a clear lid stays clickable.
            let pass = RenderPassDescriptor::new();
            let c = pass.color_attachments().object_at(0).unwrap();
            c.set_texture(Some(&t.ids));
            c.set_load_action(MTLLoadAction::Clear);
            c.set_store_action(MTLStoreAction::Store);
            c.set_clear_color(MTLClearColor::new(0.0, 0.0, 0.0, 0.0));
            let d = pass.depth_attachment().unwrap();
            d.set_texture(Some(&t.depth));
            d.set_load_action(MTLLoadAction::Clear);
            d.set_store_action(MTLStoreAction::DontCare);
            d.set_clear_depth(0.0);
            let enc = cmd.new_render_command_encoder(pass);
            bind(enc);
            enc.set_render_pipeline_state(&self.id);
            enc.set_depth_stencil_state(&self.depth_write);
            draw(enc, &self.scene, 0, self.scene.solid);
            draw(enc, &self.overlay, 0, self.overlay.solid);
            enc.end_encoding();

            // Selection and hover, drawn over the resolved colour.
            let ((sel_id, sel_comp), (hov_id, hov_comp)) = (target(opts.selected), target(opts.hovered));
            let a = opts.accent;
            let post = Post { accent: [a[0] as f32 / 255.0, a[1] as f32 / 255.0, a[2] as f32 / 255.0, 1.0], sel_id, sel_comp, hov_id, hov_comp };
            let pass = RenderPassDescriptor::new();
            let c = pass.color_attachments().object_at(0).unwrap();
            c.set_texture(Some(&t.shown));
            c.set_load_action(MTLLoadAction::DontCare);
            c.set_store_action(MTLStoreAction::Store);
            let enc = cmd.new_render_command_encoder(pass);
            enc.set_render_pipeline_state(&self.post);
            enc.set_fragment_texture(0, Some(&t.color));
            enc.set_fragment_texture(1, Some(&t.ids));
            enc.set_fragment_bytes(0, std::mem::size_of::<Post>() as u64, (&post as *const Post).cast());
            enc.draw_primitives(MTLPrimitiveType::Triangle, 0, 3);
            enc.end_encoding();

            if !shared {
                let blit = cmd.new_blit_command_encoder();
                blit.synchronize_resource(&t.shown);
                blit.synchronize_resource(&t.ids);
                blit.end_encoding();
            }
            cmd.commit();
            cmd.wait_until_completed();

            let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w as u64, height: h as u64, depth: 1 } };
            let mut rgba = vec![0u8; w * h * 4];
            let mut ids = vec![0u32; w * h];
            t.shown.get_bytes(rgba.as_mut_ptr().cast(), (w * 4) as u64, region, 0);
            t.ids.get_bytes(ids.as_mut_ptr().cast(), (w * 4) as u64, region, 0);
            Frame { w, h, rgba, ids, bgra: true }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Pick, SceneOptions, build_scene, render};
    use mantis_core::{Library, blocks};

    /// The GPU and CPU renderers must agree on what is under every pixel,
    /// or clicking would select the wrong thing.
    #[test]
    fn gpu_and_cpu_agree_on_picking_and_colour() {
        let Some(mut gpu) = GpuRenderer::new() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let board = blocks::demo_board(&Library::builtin()).unwrap();
        let scene = build_scene(&board, &SceneOptions::default(), &Default::default());
        gpu.set_scene(&scene);
        for top_down in [true, false] {
            let cam = Camera::fit(34.0, 50.0, 1.25, top_down);
            let opts = RenderOptions { ssaa: 1, ..Default::default() };
            let (w, h) = (500, 400);
            let cpu = render(&scene, &cam, w, h, &opts);
            let g = gpu.render(&cam, w, h, &opts);
            assert!(g.bgra && !cpu.bgra);
            let same = cpu.ids.iter().zip(&g.ids).filter(|(a, b)| a == b).count();
            // Edges differ by a pixel between rasterisers; the interiors must match.
            assert!(same as f64 / (w * h) as f64 > 0.985, "only {same} of {} pixels agree (top_down={top_down})", w * h);
            // The module's shield is the same grey in both, away from its edges.
            let s = cam.project([17.0, 36.0, 3.2], w as f32, h as f32).unwrap();
            let i = s[1] as usize * w + s[0] as usize;
            assert_eq!(Pick::decode(g.ids[i]), Pick::Component(board.comp_index("U2").unwrap()));
            for ch in 0..3 {
                let (c, gch) = (cpu.rgba[i * 4 + ch] as i32, g.rgba[i * 4 + (2 - ch)] as i32);
                assert!((c - gch).abs() <= 3, "channel {ch}: cpu {c} gpu {gch}");
            }
            // Selecting the module tints it the same way in both renderers.
            let chosen = RenderOptions { selected: Pick::Component(board.comp_index("U2").unwrap()), ..opts };
            let (cpu_sel, gpu_sel) = (render(&scene, &cam, w, h, &chosen), gpu.render(&cam, w, h, &chosen));
            for ch in 0..3 {
                let (c, gch) = (cpu_sel.rgba[i * 4 + ch] as i32, gpu_sel.rgba[i * 4 + (2 - ch)] as i32);
                assert!((c - gch).abs() <= 3, "selected channel {ch}: cpu {c} gpu {gch}");
                assert_ne!(cpu.rgba[i * 4 + ch], cpu_sel.rgba[i * 4 + ch]);
            }
            let differing = cpu_sel.rgba.chunks_exact(4).zip(gpu_sel.rgba.chunks_exact(4)).filter(|(a, b)| (a[0] as i32 - b[2] as i32).abs() > 40).count();
            assert!((differing as f64) < (w * h) as f64 * 0.02, "{differing} pixels differ with a selection");
        }
    }
}
