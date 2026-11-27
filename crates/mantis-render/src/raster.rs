//! Stickers as pictures: their SVG drawn into pixels the renderers can lay on a surface.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// A picture, row by row from the top, four bytes a pixel: red, green, blue and coverage,
/// with the colour already multiplied by the coverage.
#[derive(Debug)]
pub struct Raster {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

impl Raster {
    /// The colour at `(u, v)`, both 0 to 1 from the top left, blended from the four nearest pixels.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u.clamp(0.0, 1.0) * self.w as f32 - 0.5).max(0.0);
        let y = (v.clamp(0.0, 1.0) * self.h as f32 - 0.5).max(0.0);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |x: usize, y: usize| {
            let i = (y * self.w + x) * 4;
            [self.rgba[i] as f32, self.rgba[i + 1] as f32, self.rgba[i + 2] as f32, self.rgba[i + 3] as f32]
        };
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
    }
}

/// How finely a sticker is drawn, and the most pixels along its longer side.
const PER_MM: f64 = 16.0;
const MOST: f64 = 1024.0;

fn fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = resvg::usvg::fontdb::Database::new();
            db.load_system_fonts();
            db.set_sans_serif_family("Helvetica Neue");
            db.set_serif_family("Times New Roman");
            db.set_monospace_family("Menlo");
            Arc::new(db)
        })
        .clone()
}

/// A sticker's SVG drawn at its size in millimetres. The same sticker is drawn once.
/// `None` when the SVG cannot be read; the sticker is then left off.
pub fn sticker(svg: &str, size_mm: [f64; 2]) -> Option<Arc<Raster>> {
    static DRAWN: OnceLock<Mutex<HashMap<u64, Option<Arc<Raster>>>>> = OnceLock::new();
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        svg.hash(&mut h);
        size_mm[0].to_bits().hash(&mut h);
        size_mm[1].to_bits().hash(&mut h);
        h.finish()
    };
    let drawn = DRAWN.get_or_init(Default::default);
    if let Some(hit) = drawn.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let made = draw(svg, size_mm).map(Arc::new);
    if let Err(e) = &made {
        eprintln!("mantis: a sticker could not be drawn: {e}");
    }
    let made = made.ok();
    let mut drawn = drawn.lock().unwrap();
    if drawn.len() > 64 {
        drawn.clear();
    }
    drawn.insert(key, made.clone());
    made
}

fn draw(svg: &str, size_mm: [f64; 2]) -> Result<Raster, String> {
    use resvg::{tiny_skia, usvg};
    let options = usvg::Options { fontdb: fonts(), font_family: "Helvetica Neue".into(), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    let k = (PER_MM).min(MOST / size_mm[0].max(size_mm[1]).max(0.1));
    let (w, h) = ((size_mm[0] * k).round().max(8.0) as u32, (size_mm[1] * k).round().max(8.0) as u32);
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("the sticker has no size")?;
    let drawn = tree.size();
    // The picture is stretched to the sticker, whatever size its markup says it is.
    let scale = tiny_skia::Transform::from_scale(w as f32 / drawn.width(), h as f32 / drawn.height());
    resvg::render(&tree, scale, &mut pixmap.as_mut());
    Ok(Raster { w: w as usize, h: h as usize, rgba: pixmap.take() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sticker_is_drawn_at_its_size_with_its_colours() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10" width="20mm" height="10mm"><rect width="10" height="10" fill="#ff0000"/><text x="11" y="8" font-size="8" fill="#00ff00">Hi</text></svg>"##;
        let r = sticker(svg, [20.0, 10.0]).unwrap();
        assert_eq!((r.w, r.h), (320, 160));
        // The left half is red; the far right corner is bare.
        let left = r.sample(0.25, 0.5);
        assert!(left[0] > 250.0 && left[1] < 5.0 && left[3] > 250.0, "{left:?}");
        assert!(r.sample(0.99, 0.02)[3] < 1.0);
        // The text was drawn: some of the right half is green.
        let green = (0..r.w * r.h).filter(|i| i % r.w > r.w / 2 && r.rgba[i * 4 + 1] > 128 && r.rgba[i * 4] < 64).count();
        assert!(green > 200, "{green} green pixels");
        assert!(sticker("<not svg", [5.0, 5.0]).is_none());
    }
}
