use crate::core::svg;
use crate::core::{Color, Size};
use crate::image::UNDRAWN_MAX;
use crate::image::atlas::{self, Atlas};

use resvg::tiny_skia;
use resvg::usvg;
use rustc_hash::{FxHashMap, FxHashSet};
use std::fs;
use std::panic;
use std::sync::Arc;

/// Entry in cache corresponding to an svg handle
pub enum Svg {
    /// Parsed svg
    Loaded(usvg::Tree),
    /// Svg not found or failed to parse
    NotFound,
}

impl Svg {
    /// Viewport width and height
    pub fn viewport_dimensions(&self) -> Size<u32> {
        match self {
            Svg::Loaded(tree) => {
                let size = tree.size();

                Size::new(size.width() as u32, size.height() as u32)
            }
            Svg::NotFound => Size::new(1, 1),
        }
    }
}

/// Caches svg vector and raster data
#[derive(Debug, Default)]
pub struct Cache {
    svgs: FxHashMap<u64, Svg>,
    rasterized: FxHashMap<(u64, u32, u32, ColorFilter), atlas::Entry>,
    svg_hits: FxHashSet<u64>,
    /// SVGs used by the last rendered frame.
    drawn: FxHashSet<u64>,
    rasterized_hits: FxHashSet<(u64, u32, u32, ColorFilter)>,
    should_trim: bool,
    loaded_since_trim: usize,
    fontdb: Option<Arc<usvg::fontdb::Database>>,
}

type ColorFilter = Option<[u8; 4]>;

impl Cache {
    /// Load svg
    pub fn load(&mut self, handle: &svg::Handle) -> &Svg {
        if self.svgs.contains_key(&handle.id()) {
            return self.svgs.get(&handle.id()).unwrap();
        }

        if self.loaded_since_trim >= UNDRAWN_MAX {
            let (svg_hits, drawn) = (&self.svg_hits, &self.drawn);
            self.svgs
                .retain(|k, _| svg_hits.contains(k) || drawn.contains(k));
            self.loaded_since_trim = 0;
            let _ = crate::diagnostics::UNDRAWN_DROPS
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        // Reuse the text renderer’s font database when available. It may already be locked during layout.
        if self.fontdb.is_none() {
            static SYSTEM_FONTS: std::sync::OnceLock<
                Arc<usvg::fontdb::Database>,
            > = std::sync::OnceLock::new();
            let fontdb = SYSTEM_FONTS.get_or_init(|| {
                if let Ok(mut text) =
                    crate::graphics::text::font_system().try_write()
                {
                    return Arc::new(text.raw().db().clone());
                }
                let mut fontdb = usvg::fontdb::Database::new();
                fontdb.load_system_fonts();
                Arc::new(fontdb)
            });
            self.fontdb = Some(Arc::clone(fontdb));
        }

        let options = usvg::Options {
            fontdb: self
                .fontdb
                .as_ref()
                .expect("fontdb must be initialized")
                .clone(),
            ..usvg::Options::default()
        };

        let svg = match handle.data() {
            svg::Data::Path(path) => fs::read_to_string(path)
                .ok()
                .and_then(|contents| {
                    usvg::Tree::from_str(&contents, &options).ok()
                })
                .map(Svg::Loaded)
                .unwrap_or(Svg::NotFound),
            svg::Data::Bytes(bytes) => {
                match usvg::Tree::from_data(bytes, &options) {
                    Ok(tree) => Svg::Loaded(tree),
                    Err(_) => Svg::NotFound,
                }
            }
        };

        self.should_trim = true;
        self.loaded_since_trim += 1;

        let _ = self.svgs.insert(handle.id(), svg);
        crate::diagnostics::SVGS
            .store(self.svgs.len(), std::sync::atomic::Ordering::Relaxed);
        self.svgs.get(&handle.id()).unwrap()
    }

    /// Load svg and upload raster data
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        belt: &mut wgpu::util::StagingBelt,
        handle: &svg::Handle,
        color: Option<Color>,
        size: Size,
        scale: f32,
        atlas: &mut Atlas,
    ) -> Option<&atlas::Entry> {
        let id = handle.id();

        let (width, height) = (
            (scale * size.width).ceil() as u32,
            (scale * size.height).ceil() as u32,
        );

        let color = color.map(Color::into_rgba8);
        let key = (id, width, height, color);

        // TODO: Optimize!
        // We currently rerasterize the SVG when its size changes. This is slow
        // as heck. A GPU rasterizer like `pathfinder` may perform better.
        // It would be cool to be able to smooth resize the `svg` example.
        if self.rasterized.contains_key(&key) {
            let _ = self.svg_hits.insert(id);
            let _ = self.rasterized_hits.insert(key);

            return self.rasterized.get(&key);
        }

        match self.load(handle) {
            Svg::Loaded(tree) => {
                if width == 0 || height == 0 {
                    return None;
                }

                // TODO: Optimize!
                // We currently rerasterize the SVG when its size changes. This is slow
                // as heck. A GPU rasterizer like `pathfinder` may perform better.
                // It would be cool to be able to smooth resize the `svg` example.
                let mut img = tiny_skia::Pixmap::new(width, height)?;

                let tree_size = tree.size().to_int_size();

                let target_size = if width > height {
                    tree_size.scale_to_width(width)
                } else {
                    tree_size.scale_to_height(height)
                };

                let transform = if let Some(target_size) = target_size {
                    let tree_size = tree_size.to_size();
                    let target_size = target_size.to_size();

                    tiny_skia::Transform::from_scale(
                        target_size.width() / tree_size.width(),
                        target_size.height() / tree_size.height(),
                    )
                } else {
                    tiny_skia::Transform::default()
                };

                // SVG rendering can panic on malformed or complex vectors.
                // We catch panics to prevent crashes and continue gracefully.
                let render =
                    panic::catch_unwind(panic::AssertUnwindSafe(|| {
                        resvg::render(tree, transform, &mut img.as_mut());
                    }));

                if let Err(error) = render {
                    log::warn!(
                        "SVG rendering for {handle:?} panicked: {error:?}"
                    );
                }

                let mut rgba = img.take();

                if let Some(color) = color {
                    rgba.chunks_exact_mut(4).for_each(|rgba| {
                        if rgba[3] > 0 {
                            rgba[0] = color[0];
                            rgba[1] = color[1];
                            rgba[2] = color[2];
                        }
                    });
                }

                let allocation = atlas
                    .upload(device, encoder, belt, width, height, &rgba)?;

                log::debug!("allocating {id} {width}x{height}");

                let _ = self.svg_hits.insert(id);
                let _ = self.rasterized_hits.insert(key);
                let _ = self.rasterized.insert(key, allocation);
                self.should_trim = true;

                self.rasterized.get(&key)
            }
            Svg::NotFound => None,
        }
    }

    /// Load svg and upload raster data
    pub fn trim(&mut self, atlas: &mut Atlas) {
        if !self.should_trim {
            return;
        }

        let svg_hits = &self.svg_hits;
        let rasterized_hits = &self.rasterized_hits;

        self.svgs.retain(|k, _| svg_hits.contains(k));
        self.rasterized.retain(|k, entry| {
            let retain = rasterized_hits.contains(k);

            if !retain {
                atlas.remove(entry);
            }

            retain
        });
        std::mem::swap(&mut self.drawn, &mut self.svg_hits);
        self.svg_hits.clear();
        self.rasterized_hits.clear();
        self.should_trim = false;
        self.loaded_since_trim = 0;
        crate::diagnostics::SVGS
            .store(self.svgs.len(), std::sync::atomic::Ordering::Relaxed);
    }
}

impl std::fmt::Debug for Svg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Svg::Loaded(_) => write!(f, "Svg::Loaded"),
            Svg::NotFound => write!(f, "Svg::NotFound"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svgs_measured_without_a_draw_stay_bounded() {
        let mut cache = Cache::default();
        for width in 1..=4 * UNDRAWN_MAX {
            let doc = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"8\"/>"
            );
            let size = cache
                .load(&svg::Handle::from_memory(doc.into_bytes()))
                .viewport_dimensions();
            assert_eq!(size, Size::new(width as u32, 8));
        }
        assert!(cache.svgs.len() <= UNDRAWN_MAX);
    }

    #[test]
    fn the_last_drawn_frames_svgs_outlive_the_undrawn_flush() {
        let doc = |width: usize| {
            svg::Handle::from_memory(format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"8\"/>").into_bytes())
        };
        let mut cache = Cache::default();
        let icons: Vec<u64> = (1..=10)
            .map(|w| {
                let h = doc(w);
                let _ = cache.load(&h);
                h.id()
            })
            .collect();
        cache.drawn = icons.iter().copied().collect();
        for width in 100..100 + 4 * UNDRAWN_MAX {
            let _ = cache.load(&doc(width));
        }
        assert!(icons.iter().all(|id| cache.svgs.contains_key(id)));
        assert!(cache.svgs.len() <= UNDRAWN_MAX + icons.len());
    }
}
