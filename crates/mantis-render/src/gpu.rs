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
    // Shine in the low byte; metal in the next.
    uint finish [[attribute(4)]];
};

struct Uniforms {
    float4x4 mvp;
    float4 light;
    // The viewer's position (w = 1), or the way toward the viewer for a view from far away (w = 0).
    float4 eye;
};

// The same sums as `shade` in lib.rs: plain surfaces lit from either side, glossy ones with a
// highlight, metal reflecting a sky above and a floor below.
static float3 shade(float3 c, float3 n, float3 v, uint finish, float3 l) {
    float k = 0.42 + 0.58 * abs(dot(n, l));
    uint shine = finish & 0xffu;
    bool metal = ((finish >> 8) & 1u) != 0u;
    if (shine == 0u && !metal) return c * k;
    if (dot(n, v) < 0.0) n = -n;
    float s = float(shine) / 255.0;
    float3 h = normalize(l + v);
    float spec = dot(n, l) > 0.0 ? pow(max(dot(n, h), 0.0), 8.0 + 120.0 * s) * (0.12 + 0.55 * s) : 0.0;
    if (metal) {
        float rz = 2.0 * dot(n, v) * n.z - v.z;
        float sky = 0.35 + 0.65 * (rz * 0.5 + 0.5);
        return clamp(c * (0.25 + 0.35 * k + 0.45 * sky) + spec * (0.55 * c + 0.45), 0.0, 1.0);
    }
    return clamp(c * k + spec * 0.8, 0.0, 1.0);
}

static float3 toward_viewer(constant Uniforms& u, float3 p) {
    return u.eye.w > 0.5 ? normalize(u.eye.xyz - p) : u.eye.xyz;
}

struct VOut {
    float4 position [[position]];
    float4 color;
    uint id [[flat]];
};

vertex VOut vs(VIn in [[stage_in]], constant Uniforms& u [[buffer(1)]]) {
    VOut o;
    o.position = u.mvp * float4(in.pos, 1.0);
    // A zero normal marks geometry that is drawn at its flat colour.
    float3 rgb = in.color.rgb;
    if (dot(in.normal, in.normal) > 0.0) {
        rgb = shade(rgb, normalize(in.normal), toward_viewer(u, in.pos), in.finish, u.light.xyz);
    }
    o.color = float4(rgb, in.color.a);
    o.id = in.id;
    return o;
}

fragment float4 fs_color(VOut in [[stage_in]]) {
    return in.color;
}

fragment uint fs_id(VOut in [[stage_in]]) {
    return in.id;
}

// Stickers: a picture laid on a surface, lit as the surface is. Its colours come already
// multiplied by their coverage.
struct DIn {
    float3 pos [[attribute(0)]];
    float3 normal [[attribute(1)]];
    float2 uv [[attribute(2)]];
    float fade [[attribute(3)]];
};

struct DOut {
    float4 position [[position]];
    float2 uv;
    float k;
    float fade;
};

vertex DOut vs_decal(DIn in [[stage_in]], constant Uniforms& u [[buffer(1)]]) {
    DOut o;
    o.position = u.mvp * float4(in.pos, 1.0);
    o.uv = in.uv;
    o.k = 0.42 + 0.58 * abs(dot(normalize(in.normal), u.light.xyz));
    o.fade = in.fade;
    return o;
}

fragment float4 fs_decal(DOut in [[stage_in]], texture2d<float> picture [[texture(0)]], sampler smooth [[sampler(0)]]) {
    float4 c = picture.sample(smooth, in.uv);
    return float4(c.rgb * in.k * in.fade, c.a * in.fade);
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
    finish: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct DecalVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    fade: f32,
}

#[repr(C)]
struct Uniforms {
    mvp: [[f32; 4]; 4],
    light: [f32; 4],
    eye: [f32; 4],
}

/// One sticker on the GPU: its triangles and its picture.
struct GpuDecal {
    buffer: Buffer,
    count: u64,
    picture: Texture,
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
            let finish = t.finish.shine as u32 | (t.finish.metal as u32) << 8;
            t.p.map(|pos| Vertex { pos, normal, color: [t.color[0], t.color[1], t.color[2], t.alpha], id: t.id, finish })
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
    decal: RenderPipelineState,
    smooth: SamplerState,
    decals: Vec<GpuDecal>,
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
        for (i, (format, offset)) in [(MTLVertexFormat::Float3, 0), (MTLVertexFormat::Float3, 12), (MTLVertexFormat::UChar4Normalized, 24), (MTLVertexFormat::UInt, 28), (MTLVertexFormat::UInt, 32)].into_iter().enumerate() {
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
        // Stickers: blended over what is drawn, coverage already in their colour, behind nothing.
        let decal = {
            let layout = VertexDescriptor::new();
            for (i, (format, offset)) in [(MTLVertexFormat::Float3, 0), (MTLVertexFormat::Float3, 12), (MTLVertexFormat::Float2, 24), (MTLVertexFormat::Float, 32)].into_iter().enumerate() {
                let a = layout.attributes().object_at(i as u64)?;
                a.set_format(format);
                a.set_offset(offset);
                a.set_buffer_index(0);
            }
            layout.layouts().object_at(0)?.set_stride(std::mem::size_of::<DecalVertex>() as u64);
            let d = RenderPipelineDescriptor::new();
            let (v, f) = (library.get_function("vs_decal", None).ok()?, library.get_function("fs_decal", None).ok()?);
            d.set_vertex_function(Some(&v));
            d.set_fragment_function(Some(&f));
            d.set_vertex_descriptor(Some(layout));
            d.set_sample_count(SAMPLES);
            d.set_depth_attachment_pixel_format(MTLPixelFormat::Depth32Float);
            let c = d.color_attachments().object_at(0)?;
            c.set_pixel_format(MTLPixelFormat::BGRA8Unorm);
            c.set_blending_enabled(true);
            c.set_source_rgb_blend_factor(MTLBlendFactor::One);
            c.set_destination_rgb_blend_factor(MTLBlendFactor::OneMinusSourceAlpha);
            c.set_source_alpha_blend_factor(MTLBlendFactor::One);
            c.set_destination_alpha_blend_factor(MTLBlendFactor::OneMinusSourceAlpha);
            device.new_render_pipeline_state(&d).ok()?
        };
        let smooth = {
            let d = SamplerDescriptor::new();
            d.set_min_filter(MTLSamplerMinMagFilter::Linear);
            d.set_mag_filter(MTLSamplerMinMagFilter::Linear);
            d.set_address_mode_s(MTLSamplerAddressMode::ClampToEdge);
            d.set_address_mode_t(MTLSamplerAddressMode::ClampToEdge);
            device.new_sampler(&d)
        };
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
        Some(GpuRenderer { queue: device.new_command_queue(), solid, clear, id, post, depth_write: depth(true), depth_test: depth(false), targets: None, scene: Batch::empty(), overlay: Batch::empty(), decal, smooth, decals: Vec::new(), shared, device })
    }

    /// Upload the scene. Call when it changes, not every frame.
    pub fn set_scene(&mut self, scene: &Scene) {
        self.scene = Batch::upload(&self.device, &scene.tris);
        self.decals = scene.decals.iter().filter_map(|d| self.upload_decal(d)).collect();
    }

    fn upload_decal(&self, d: &crate::Decal) -> Option<GpuDecal> {
        let fade = d.alpha as f32 / 255.0;
        let verts: Vec<DecalVertex> = d
            .tris
            .iter()
            .flat_map(|t| {
                let p = t.map(|v| [v[0], v[1], v[2]]);
                let normal = norm(cross(sub(p[1], p[0]), sub(p[2], p[0])));
                t.map(|v| DecalVertex { pos: [v[0], v[1], v[2]], normal, uv: [v[3], v[4]], fade })
            })
            .collect();
        if verts.is_empty() {
            return None;
        }
        let buffer = self.device.new_buffer_with_data(verts.as_ptr().cast(), (verts.len() * std::mem::size_of::<DecalVertex>()) as u64, MTLResourceOptions::StorageModeShared);
        let (w, h) = (d.image.w as u64, d.image.h as u64);
        let desc = TextureDescriptor::new();
        desc.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
        desc.set_width(w);
        desc.set_height(h);
        desc.set_usage(MTLTextureUsage::ShaderRead);
        let picture = self.device.new_texture(&desc);
        let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
        picture.replace_region(region, 0, d.image.rgba.as_ptr().cast(), w * 4);
        Some(GpuDecal { buffer, count: verts.len() as u64, picture })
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
            let (viewer, from_point) = cam.viewer();
            let l = norm(crate::LIGHT);
            let uniforms = Uniforms { mvp: cam.matrix(w as f32, h as f32), light: [l[0], l[1], l[2], 0.0], eye: [viewer[0], viewer[1], viewer[2], if from_point { 1.0 } else { 0.0 }] };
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
            // Stickers on what is solid, before anything see-through is laid over them.
            if !self.decals.is_empty() {
                enc.set_render_pipeline_state(&self.decal);
                enc.set_depth_stencil_state(&self.depth_test);
                enc.set_fragment_sampler_state(0, Some(&self.smooth));
                for d in &self.decals {
                    enc.set_vertex_buffer(0, Some(&d.buffer), 0);
                    enc.set_fragment_texture(0, Some(&d.picture));
                    enc.draw_primitives(MTLPrimitiveType::Triangle, 0, d.count);
                }
            }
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
            let differing = cpu_sel.rgba.as_chunks::<4>().0.iter().zip(gpu_sel.rgba.as_chunks::<4>().0.iter()).filter(|(a, b)| (a[0] as i32 - b[2] as i32).abs() > 40).count();
            assert!((differing as f64) < (w * h) as f64 * 0.02, "{differing} pixels differ with a selection");
        }
    }

    /// A milled aluminium block with a red sticker on top: both renderers shade the metal the
    /// same way, lay the sticker on it, and leave the block clickable through the sticker.
    #[test]
    fn gpu_and_cpu_agree_on_metal_and_stickers() {
        let Some(mut gpu) = GpuRenderer::new() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let (lo, hi) = ([0.0f32, 0.0, 0.0], [40.0f32, 30.0, 10.0]);
        let c = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
        let faces = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let id = Pick::Piece(0).encode();
        let finish = crate::Finish { shine: 150, metal: true };
        let mut scene = Scene::default();
        for f in faces {
            for t in [[c(f[0]), c(f[1]), c(f[2])], [c(f[0]), c(f[2]), c(f[3])]] {
                scene.tris.push(Tri { p: t, color: [176, 180, 186], id, lit: true, alpha: 255, finish });
            }
        }
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10" width="20mm" height="10mm"><rect width="20" height="10" fill="#e02020"/></svg>"##;
        let image = crate::raster::sticker(svg, [20.0, 10.0]).unwrap();
        let (x0, x1, y0, y1, z) = (10.0, 30.0, 10.0, 20.0, 10.05);
        let tris = vec![[[x0, y0, z, 0.0, 1.0], [x1, y0, z, 1.0, 1.0], [x1, y1, z, 1.0, 0.0]], [[x0, y0, z, 0.0, 1.0], [x1, y1, z, 1.0, 0.0], [x0, y1, z, 0.0, 0.0]]];
        scene.decals.push(crate::Decal { member: mantis_core::mech::Member::Piece(0), tris, image, alpha: 255 });
        gpu.set_scene(&scene);
        let cam = Camera { target: [20.0, 15.0, 5.0], yaw: -0.5, pitch: 0.85, dist: 90.0, ortho: false };
        let (w, h) = (400, 300);
        let opts = RenderOptions { ssaa: 1, ..Default::default() };
        let (cpu, g) = (render(&scene, &cam, w, h, &opts), gpu.render(&cam, w, h, &opts));
        let at = |p: [f32; 3]| {
            let s = cam.project(p, w as f32, h as f32).unwrap();
            s[1] as usize * w + s[0] as usize
        };
        let rgb = |f: &Frame, i: usize| if f.bgra { [f.rgba[i * 4 + 2], f.rgba[i * 4 + 1], f.rgba[i * 4]] } else { [f.rgba[i * 4], f.rgba[i * 4 + 1], f.rgba[i * 4 + 2]] };
        // The sticker is red in both, and the block under it is still what is picked there.
        let sticker = at([20.0, 15.0, 10.0]);
        for f in [&cpu, &g] {
            let [r, gr, b] = rgb(f, sticker);
            assert!(r > 150 && gr < 80 && b < 80, "sticker {:?} (bgra {})", [r, gr, b], f.bgra);
            assert_eq!(Pick::decode(f.ids[sticker]), Pick::Piece(0));
        }
        // Bare metal beside it is lit the same way by both.
        let metal = at([4.0, 4.0, 10.0]);
        let (a, b) = (rgb(&cpu, metal), rgb(&g, metal));
        for k in 0..3 {
            assert!((a[k] as i32 - b[k] as i32).abs() <= 10, "metal: cpu {a:?} gpu {b:?}");
        }
        // And it is not the plain grey a matte surface of that colour would be.
        let matte = crate::shade([176, 180, 186], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], crate::Finish::default());
        assert_ne!(a, matte);
    }
}
