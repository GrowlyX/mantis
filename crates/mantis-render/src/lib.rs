//! Software 3D renderer for boards.
//!
//! A z-buffered triangle rasteriser that also writes a per-pixel object id, so
//! picking is a single array lookup and always agrees with what is on screen.
//! It runs headless, which lets tests and the CLI render the same frames the
//! app shows.

// Colour maths indexes several arrays by channel in one loop, and scene builders take
// the whole of what they draw from.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

#[cfg(target_os = "macos")]
pub mod gpu;
pub mod raster;
mod scene;
pub mod replay;
pub mod shots;

pub use scene::{CaseView, Decal, Finish, Scene, SceneOptions, Tri, ViewMode, build_object, build_scene, build_wires, build_wires_except, posed, slab_under, wire_tube};

/// What a pixel belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Pick {
    None,
    Board,
    Component(usize),
    Pad { comp: usize, pad: usize },
    Track(usize),
    Via(usize),
    /// An off-board item such as a display module or battery.
    Mechanical(usize),
    /// A mounting hole and its screw.
    Mount(usize),
    /// A piece of the enclosure.
    Piece(usize),
    Wire(usize),
}

impl Pick {
    pub fn encode(self) -> u32 {
        match self {
            Pick::None => 0,
            Pick::Board => 1 << 28,
            Pick::Component(c) => 2 << 28 | c as u32,
            Pick::Pad { comp, pad } => 3 << 28 | (comp as u32 & 0x3fff) << 14 | (pad as u32 & 0x3fff),
            Pick::Track(i) => 4 << 28 | i as u32,
            Pick::Via(i) => 5 << 28 | i as u32,
            Pick::Mechanical(i) => 6 << 28 | i as u32,
            Pick::Mount(i) => 7 << 28 | i as u32,
            Pick::Piece(i) => 8 << 28 | i as u32,
            Pick::Wire(i) => 9 << 28 | i as u32,
        }
    }

    pub fn decode(v: u32) -> Pick {
        let body = v & 0x0fff_ffff;
        match v >> 28 {
            1 => Pick::Board,
            2 => Pick::Component(body as usize),
            3 => Pick::Pad { comp: (body >> 14) as usize, pad: (body & 0x3fff) as usize },
            4 => Pick::Track(body as usize),
            5 => Pick::Via(body as usize),
            6 => Pick::Mechanical(body as usize),
            7 => Pick::Mount(body as usize),
            8 => Pick::Piece(body as usize),
            9 => Pick::Wire(body as usize),
            _ => Pick::None,
        }
    }
}

pub type V3 = [f32; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt().max(1e-9);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// Orbit camera. Distances are millimetres; +Z is up out of the board's top face.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Camera {
    pub target: V3,
    /// Rotation about the vertical axis, radians.
    pub yaw: f32,
    /// Elevation above the board plane, radians. Half a turn's quarter looks straight down.
    pub pitch: f32,
    pub dist: f32,
    pub ortho: bool,
}

const HALF_FOV_TAN: f32 = 0.364; // 40 degree vertical field of view

impl Camera {
    /// Frame a board of the given size.
    pub fn fit(w_mm: f32, h_mm: f32, aspect: f32, top_down: bool) -> Camera {
        let aspect = aspect.max(0.1);
        let dist = if top_down {
            let need_v = h_mm / 2.0 / HALF_FOV_TAN;
            let need_h = w_mm / 2.0 / (HALF_FOV_TAN * aspect);
            need_v.max(need_h) * 1.12
        } else {
            // Seen at an angle the board can present its diagonal, so frame the
            // sphere around it; that holds for any orbit position.
            let radius = w_mm.hypot(h_mm) / 2.0 + 4.0;
            (radius / HALF_FOV_TAN).max(radius / (HALF_FOV_TAN * aspect)) * 0.8
        };
        Camera {
            target: [w_mm / 2.0, h_mm / 2.0, 0.0],
            yaw: if top_down { 0.0 } else { -0.5 },
            pitch: if top_down { std::f32::consts::FRAC_PI_2 } else { 0.85 },
            dist,
            ortho: top_down,
        }
    }

    /// Frame everything in a box from `lo` to `hi`, seen from the usual angle.
    pub fn fit_box(lo: [f32; 3], hi: [f32; 3], aspect: f32) -> Camera {
        let aspect = aspect.max(0.1);
        let size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        let radius = (size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt() / 2.0 + 4.0;
        Camera {
            target: [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0],
            yaw: -0.5,
            pitch: 0.85,
            dist: (radius / HALF_FOV_TAN).max(radius / (HALF_FOV_TAN * aspect)) * 0.85,
            ortho: false,
        }
    }

    fn basis(&self) -> (V3, V3, V3, V3) {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let f = [-sy * cp, cy * cp, -sp];
        let u = [-sy * sp, cy * sp, cp];
        let r = cross(f, u);
        let eye = [self.target[0] - f[0] * self.dist, self.target[1] - f[1] * self.dist, self.target[2] - f[2] * self.dist];
        (eye, r, u, f)
    }

    /// Where the viewer is, for shading: `(eye, true)` for a point of view, or `(toward
    /// the viewer, false)` for a view from infinitely far away.
    pub fn viewer(&self) -> (V3, bool) {
        let (eye, _, _, f) = self.basis();
        if self.ortho { ([-f[0], -f[1], -f[2]], false) } else { (eye, true) }
    }

    fn scale(&self, h: f32) -> f32 {
        h / 2.0 / HALF_FOV_TAN
    }

    /// World point to (screen x, screen y, depth key). Larger depth key is nearer.
    pub fn project(&self, p: V3, w: f32, h: f32) -> Option<[f32; 3]> {
        let (eye, r, u, f) = self.basis();
        let v = sub(p, eye);
        let (x, y, z) = (dot(v, r), dot(v, u), dot(v, f));
        let k = self.scale(h);
        if self.ortho {
            let s = k / self.dist;
            Some([w / 2.0 + x * s, h / 2.0 - y * s, -z])
        } else if z > 0.5 {
            Some([w / 2.0 + x / z * k, h / 2.0 - y / z * k, 1.0 / z])
        } else {
            None
        }
    }

    /// Where the ray through a pixel meets the board's top surface (z = 0).
    pub fn unproject(&self, sx: f32, sy: f32, w: f32, h: f32) -> Option<[f32; 2]> {
        self.unproject_at(sx, sy, w, h, 0.0)
    }

    /// Where the ray through a pixel meets the horizontal plane at height `z`.
    pub fn unproject_at(&self, sx: f32, sy: f32, w: f32, h: f32, z: f32) -> Option<[f32; 2]> {
        let (eye, r, u, f) = self.basis();
        let k = self.scale(h);
        let (ax, ay) = (sx - w / 2.0, -(sy - h / 2.0));
        let (origin, dir) = if self.ortho {
            let s = self.dist / k;
            ([eye[0] + r[0] * ax * s + u[0] * ay * s, eye[1] + r[1] * ax * s + u[1] * ay * s, eye[2] + r[2] * ax * s + u[2] * ay * s], f)
        } else {
            (eye, norm([r[0] * ax / k + u[0] * ay / k + f[0], r[1] * ax / k + u[1] * ay / k + f[1], r[2] * ax / k + u[2] * ay / k + f[2]]))
        };
        if dir[2].abs() < 1e-6 {
            return None;
        }
        let t = (z - origin[2]) / dir[2];
        (t > 0.0).then(|| [origin[0] + dir[0] * t, origin[1] + dir[1] * t])
    }

    /// The same projection as [`Camera::project`], as a column-major matrix
    /// for the GPU. Depth comes out reversed: 1 at the near plane, toward 0 far away.
    pub fn matrix(&self, w: f32, h: f32) -> [[f32; 4]; 4] {
        let (eye, r, u, f) = self.basis();
        let k = self.scale(h);
        let rows: [[f32; 4]; 4] = if self.ortho {
            let s = k / self.dist;
            let far = self.dist * 4.0;
            let (sx, sy) = (s / (w / 2.0), s / (h / 2.0));
            [
                [r[0] * sx, r[1] * sx, r[2] * sx, -dot(r, eye) * sx],
                [u[0] * sy, u[1] * sy, u[2] * sy, -dot(u, eye) * sy],
                [-f[0] / far, -f[1] / far, -f[2] / far, 1.0 + dot(f, eye) / far],
                [0.0, 0.0, 0.0, 1.0],
            ]
        } else {
            let near = 0.5;
            let (sx, sy) = (k / (w / 2.0), k / (h / 2.0));
            [
                [r[0] * sx, r[1] * sx, r[2] * sx, -dot(r, eye) * sx],
                [u[0] * sy, u[1] * sy, u[2] * sy, -dot(u, eye) * sy],
                [0.0, 0.0, 0.0, near],
                [f[0], f[1], f[2], -dot(f, eye)],
            ]
        };
        std::array::from_fn(|col| std::array::from_fn(|row| rows[row][col]))
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.ortho = false;
        self.yaw -= dx * 0.008;
        self.pitch = (self.pitch + dy * 0.008).clamp(-1.5, 1.55);
    }

    /// Slide the target so the board follows the pointer by (dx, dy) pixels.
    pub fn pan(&mut self, dx: f32, dy: f32, h: f32) {
        let (_, r, u, _) = self.basis();
        let s = self.dist / self.scale(h);
        for i in 0..3 {
            self.target[i] += (-r[i] * dx + u[i] * dy) * s;
        }
    }

    pub fn zoom(&mut self, factor: f32) {
        self.dist = (self.dist * factor).clamp(4.0, 2000.0);
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    /// RGBA, 8 bits per channel, row-major from the top.
    pub rgba: Vec<u8>,
    pub ids: Vec<u32>,
    /// True when the colour bytes are in B, G, R, A order (GPU frames).
    pub bgra: bool,
}

impl Frame {
    pub fn pick(&self, x: usize, y: usize) -> Pick {
        if x >= self.w || y >= self.h {
            return Pick::None;
        }
        Pick::decode(self.ids[y * self.w + x])
    }

    /// The frame as PNG bytes.
    pub fn png(&self) -> Vec<u8> {
        let mut rgba = self.rgba.clone();
        if self.bgra {
            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        }
        let mut out = std::io::Cursor::new(Vec::new());
        let _ = image::write_buffer_with_format(&mut out, &rgba, self.w as u32, self.h as u32, image::ColorType::Rgba8, image::ImageFormat::Png);
        out.into_inner()
    }

    pub fn save_png(&self, path: &std::path::Path) -> image::ImageResult<()> {
        if self.bgra {
            let mut rgba = self.rgba.clone();
            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
            return image::save_buffer(path, &rgba, self.w as u32, self.h as u32, image::ColorType::Rgba8);
        }
        image::save_buffer(path, &self.rgba, self.w as u32, self.h as u32, image::ColorType::Rgba8)
    }
}

#[derive(Copy, Clone, Debug)]
pub struct RenderOptions {
    pub background: [u8; 3],
    /// Samples per pixel along each axis. 1 is fast; 2 smooths edges.
    pub ssaa: usize,
    pub selected: Pick,
    pub hovered: Pick,
    pub accent: [u8; 3],
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { background: [24, 26, 30], ssaa: 2, selected: Pick::None, hovered: Pick::None, accent: [64, 156, 255] }
    }
}

/// Where the light comes from. Both renderers light with it.
pub const LIGHT: V3 = [0.35, -0.45, 0.82];

/// The colour of a surface facing `n` (unit), seen from `v` (unit, toward the viewer). Plain
/// surfaces are lit from either side, as they always were; glossy ones catch a highlight, and
/// metal reflects a sky above and a floor below. The Metal shader does the same sums.
pub fn shade(color: [u8; 3], n: V3, v: V3, finish: Finish) -> [u8; 3] {
    let l = norm(LIGHT);
    let k = 0.42 + 0.58 * dot(n, l).abs();
    if finish.shine == 0 && !finish.metal {
        return color.map(|c| (c as f32 * k) as u8);
    }
    let n = if dot(n, v) < 0.0 { [-n[0], -n[1], -n[2]] } else { n };
    let s = finish.shine as f32 / 255.0;
    let h = norm([l[0] + v[0], l[1] + v[1], l[2] + v[2]]);
    let spec = if dot(n, l) > 0.0 { dot(n, h).max(0.0).powf(8.0 + 120.0 * s) * (0.12 + 0.55 * s) } else { 0.0 };
    let out: [f32; 3] = if finish.metal {
        let nv = dot(n, v);
        let reflected_z = 2.0 * nv * n[2] - v[2];
        let sky = 0.35 + 0.65 * (reflected_z * 0.5 + 0.5);
        color.map(|c| c as f32 * (0.25 + 0.35 * k + 0.45 * sky) + spec * (0.55 * c as f32 + 0.45 * 255.0))
    } else {
        color.map(|c| c as f32 * k + spec * 255.0 * 0.8)
    };
    out.map(|c| c.clamp(0.0, 255.0) as u8)
}

struct ScreenTri {
    p: [[f32; 3]; 3],
    color: [u8; 3],
    alpha: u8,
    id: u32,
    min_y: i32,
    max_y: i32,
}

pub fn render(scene: &Scene, cam: &Camera, w: usize, h: usize, opts: &RenderOptions) -> Frame {
    let ss = opts.ssaa.clamp(1, 3);
    let (sw, sh) = (w.max(1) * ss, h.max(1) * ss);
    let (viewer, from_point) = cam.viewer();
    let view = |p: V3| if from_point { norm(sub(viewer, p)) } else { viewer };

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 12);
    let project = |part: &[scene::Tri]| -> Vec<ScreenTri> {
        let mut out = Vec::with_capacity(part.len());
        for t in part {
            let (Some(a), Some(b), Some(c)) = (cam.project(t.p[0], sw as f32, sh as f32), cam.project(t.p[1], sw as f32, sh as f32), cam.project(t.p[2], sw as f32, sh as f32)) else {
                continue;
            };
            let min_y = a[1].min(b[1]).min(c[1]).floor() as i32;
            let max_y = a[1].max(b[1]).max(c[1]).ceil() as i32;
            let (min_x, max_x) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
            if max_y < 0 || min_y >= sh as i32 || max_x < 0.0 || min_x >= sw as f32 {
                continue;
            }
            let color = if t.lit {
                let n = norm(cross(sub(t.p[1], t.p[0]), sub(t.p[2], t.p[0])));
                let centre = [(t.p[0][0] + t.p[1][0] + t.p[2][0]) / 3.0, (t.p[0][1] + t.p[1][1] + t.p[2][1]) / 3.0, (t.p[0][2] + t.p[1][2] + t.p[2][2]) / 3.0];
                shade(t.color, n, view(centre), t.finish)
            } else {
                t.color
            };
            out.push(ScreenTri { p: [a, b, c], color, alpha: t.alpha, id: t.id, min_y, max_y });
        }
        out
    };
    // Real part models can add hundreds of thousands of triangles, so project in parallel.
    let chunk = scene.tris.len().div_ceil(threads).max(1);
    let tris: Vec<ScreenTri> = std::thread::scope(|s| {
        let handles: Vec<_> = scene.tris.chunks(chunk).map(|part| s.spawn(|| project(part))).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });

    // Stickers: each corner on screen with where it falls on the picture, and how it is lit.
    let decals: Vec<ScreenDecal> = scene
        .decals
        .iter()
        .flat_map(|d| {
            d.tris.iter().filter_map(move |t| {
                let at = |v: [f32; 5]| cam.project([v[0], v[1], v[2]], sw as f32, sh as f32);
                let (a, b, c) = (at(t[0])?, at(t[1])?, at(t[2])?);
                let p = t.map(|v| [v[0], v[1], v[2]]);
                let n = norm(cross(sub(p[1], p[0]), sub(p[2], p[0])));
                let k = 0.42 + 0.58 * dot(n, norm(LIGHT)).abs();
                Some(ScreenDecal { p: [a, b, c], uv: t.map(|v| [v[3], v[4]]), image: d.image.clone(), k, alpha: d.alpha as f32 / 255.0 })
            })
        })
        .collect();

    let mut color = vec![0u8; sw * sh * 3];
    for px in color.as_chunks_mut::<3>().0 {
        px.copy_from_slice(&opts.background);
    }
    let mut ids = vec![0u32; sw * sh];
    let mut depth = vec![f32::NEG_INFINITY; sw * sh];

    let band = sh.div_ceil(threads);
    std::thread::scope(|s| {
        let tris = &tris;
        for (i, ((cband, iband), dband)) in color.chunks_mut(band * sw * 3).zip(ids.chunks_mut(band * sw)).zip(depth.chunks_mut(band * sw)).enumerate() {
            let decals = &decals;
            s.spawn(move || raster_band(tris, decals, cband, iband, dband, sw, i * band));
        }
    });

    // Resolve to the output size. Ids come from one sample so they stay exact.
    let mut rgba = vec![255u8; w * h * 4];
    let mut out_ids = vec![0u32; w * h];
    let n = (ss * ss) as u32;
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0u32; 3];
            for dy in 0..ss {
                for dx in 0..ss {
                    let i = ((y * ss + dy) * sw + x * ss + dx) * 3;
                    acc[0] += color[i] as u32;
                    acc[1] += color[i + 1] as u32;
                    acc[2] += color[i + 2] as u32;
                }
            }
            let o = (y * w + x) * 4;
            rgba[o] = (acc[0] / n) as u8;
            rgba[o + 1] = (acc[1] / n) as u8;
            rgba[o + 2] = (acc[2] / n) as u8;
            out_ids[y * w + x] = ids[(y * ss) * sw + x * ss];
        }
    }
    let mut frame = Frame { w, h, rgba, ids: out_ids, bgra: false };
    highlight(&mut frame, opts.hovered, [255, 255, 255], 0.10, 1);
    highlight(&mut frame, opts.selected, opts.accent, 0.30, 2);
    frame
}

struct ScreenDecal {
    p: [[f32; 3]; 3],
    uv: [[f32; 2]; 3],
    image: std::sync::Arc<raster::Raster>,
    k: f32,
    alpha: f32,
}

/// Lay stickers over what is drawn: each pixel of one that is not behind something takes its
/// colour from the picture, lit as the surface under it is.
fn raster_decals(decals: &[ScreenDecal], color: &mut [u8], depth: &[f32], sw: usize, y0: usize, rows: usize) {
    let (band_min, band_max) = (y0 as i32, (y0 + rows) as i32 - 1);
    for d in decals {
        let [a, b, c] = d.p;
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() < 1e-7 {
            continue;
        }
        let inv = 1.0 / area;
        let y_lo = (a[1].min(b[1]).min(c[1]).floor() as i32).max(band_min);
        let y_hi = (a[1].max(b[1]).max(c[1]).ceil() as i32).min(band_max);
        let x_lo = (a[0].min(b[0]).min(c[0]).floor() as i32).max(0);
        let x_hi = (a[0].max(b[0]).max(c[0]).ceil() as i32).min(sw as i32 - 1);
        for y in y_lo..=y_hi {
            let py = y as f32 + 0.5;
            let row = (y as usize - y0) * sw;
            for x in x_lo..=x_hi {
                let px = x as f32 + 0.5;
                let w0 = ((b[0] - px) * (c[1] - py) - (b[1] - py) * (c[0] - px)) * inv;
                let w1 = ((c[0] - px) * (a[1] - py) - (c[1] - py) * (a[0] - px)) * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let i = row + x as usize;
                let z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                // On the surface or in front of it; a little behind is the surface itself.
                if z < depth[i] - depth[i].abs() * 1e-4 - 1e-6 {
                    continue;
                }
                let u = w0 * d.uv[0][0] + w1 * d.uv[1][0] + w2 * d.uv[2][0];
                let v = w0 * d.uv[0][1] + w1 * d.uv[1][1] + w2 * d.uv[2][1];
                let s = d.image.sample(u, v);
                let cover = s[3] / 255.0 * d.alpha;
                for ch in 0..3 {
                    let under = color[i * 3 + ch] as f32;
                    color[i * 3 + ch] = (s[ch] * d.k * d.alpha + under * (1.0 - cover)).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

fn raster_band(tris: &[ScreenTri], decals: &[ScreenDecal], color: &mut [u8], ids: &mut [u32], depth: &mut [f32], sw: usize, y0: usize) {
    let rows = ids.len() / sw;
    let (band_min, band_max) = (y0 as i32, (y0 + rows) as i32 - 1);
    // Solid geometry first, then stickers on it, then see-through geometry blended over both.
    for clear in [false, true] {
        if clear {
            raster_decals(decals, color, depth, sw, y0, rows);
        }
        for t in tris.iter().filter(|t| (t.alpha < 255) == clear) {
            if t.max_y < band_min || t.min_y > band_max {
                continue;
            }
            let [a, b, c] = t.p;
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if area.abs() < 1e-7 {
                continue;
            }
            let inv = 1.0 / area;
            let x_lo = (a[0].min(b[0]).min(c[0]).floor() as i32).max(0);
            let x_hi = (a[0].max(b[0]).max(c[0]).ceil() as i32).min(sw as i32 - 1);
            let y_lo = t.min_y.max(band_min);
            let y_hi = t.max_y.min(band_max);
            let k = t.alpha as u32;
            for y in y_lo..=y_hi {
                let py = y as f32 + 0.5;
                let row = (y as usize - y0) * sw;
                for x in x_lo..=x_hi {
                    let px = x as f32 + 0.5;
                    let w0 = ((b[0] - px) * (c[1] - py) - (b[1] - py) * (c[0] - px)) * inv;
                    let w1 = ((c[0] - px) * (a[1] - py) - (c[1] - py) * (a[0] - px)) * inv;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                    let i = row + x as usize;
                    if z <= depth[i] {
                        continue;
                    }
                    if clear {
                        // Blend without claiming the pixel, so what is inside stays clickable.
                        for ch in 0..3 {
                            color[i * 3 + ch] = ((t.color[ch] as u32 * k + color[i * 3 + ch] as u32 * (255 - k)) / 255) as u8;
                        }
                    } else {
                        depth[i] = z;
                        ids[i] = t.id;
                        color[i * 3..i * 3 + 3].copy_from_slice(&t.color);
                    }
                }
            }
        }
    }
}

/// Tint an object and trace its silhouette.
fn highlight(frame: &mut Frame, pick: Pick, tint: [u8; 3], strength: f32, outline: i32) {
    if matches!(pick, Pick::None | Pick::Board) {
        return;
    }
    // Selecting a component also lights its pads.
    let hit = |id: u32| match (pick, Pick::decode(id)) {
        (Pick::Component(c), Pick::Pad { comp, .. }) => comp == c,
        (p, q) => p == q,
    };
    let tint = if frame.bgra { [tint[2], tint[1], tint[0]] } else { tint };
    let (w, h) = (frame.w as i32, frame.h as i32);
    let mask: Vec<bool> = frame.ids.iter().map(|&id| hit(id)).collect();
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let o = i * 4;
            if mask[i] {
                for k in 0..3 {
                    frame.rgba[o + k] = (frame.rgba[o + k] as f32 * (1.0 - strength) + tint[k] as f32 * strength) as u8;
                }
            } else {
                let near = (-outline..=outline).any(|dy| {
                    (-outline..=outline).any(|dx| {
                        let (nx, ny) = (x + dx, y + dy);
                        nx >= 0 && ny >= 0 && nx < w && ny < h && mask[(ny * w + nx) as usize]
                    })
                });
                if near {
                    frame.rgba[o..o + 3].copy_from_slice(&tint);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::{Library, blocks};

    #[test]
    fn pick_round_trips() {
        for p in [Pick::None, Pick::Board, Pick::Component(19), Pick::Pad { comp: 7, pad: 39 }, Pick::Track(291), Pick::Via(25)] {
            assert_eq!(Pick::decode(p.encode()), p);
        }
    }

    #[test]
    fn unproject_inverts_project() {
        for cam in [Camera::fit(34.0, 50.0, 1.2, true), Camera::fit(34.0, 50.0, 1.2, false)] {
            let s = cam.project([10.0, 20.0, 0.0], 800.0, 600.0).unwrap();
            let p = cam.unproject(s[0], s[1], 800.0, 600.0).unwrap();
            assert!((p[0] - 10.0).abs() < 1e-2 && (p[1] - 20.0).abs() < 1e-2, "{p:?}");
        }
    }

    #[test]
    fn centre_of_a_top_down_frame_hits_the_module() {
        let board = blocks::demo_board(&Library::builtin()).unwrap();
        let scene = build_scene(&board, &SceneOptions::default(), &Default::default());
        let cam = Camera::fit(34.0, 50.0, 1.0, true);
        let frame = render(&scene, &cam, 300, 300, &RenderOptions { ssaa: 1, ..Default::default() });
        // The module body sits over (17, 40) mm.
        let s = cam.project([17.0, 40.0, 0.0], 300.0, 300.0).unwrap();
        let module = board.comp_index("U2").unwrap();
        assert_eq!(frame.pick(s[0] as usize, s[1] as usize), Pick::Component(module));
        assert_eq!(frame.pick(1, 1), Pick::None);
    }
}
