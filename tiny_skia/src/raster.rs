use crate::core::image as raster;
use crate::core::{Rectangle, Size};
use crate::graphics;

use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::hash_map;

#[derive(Debug)]
pub struct Pipeline {
    cache: RefCell<Cache>,
    // Cache resampled images by their device-pixel dimensions.
    scaled: FxHashMap<ScaledKey, (tiny_skia::Pixmap, bool)>,
    scaled_hits: FxHashSet<ScaledKey>,
}

type ScaledKey = (raster::Id, u32, u32, bool, [u32; 4]);

/// Larger copies are not kept; such an image is resampled as it is drawn.
const SCALED_MAX_PIXELS: u32 = 4096 * 4096;

impl Pipeline {
    pub fn new() -> Self {
        Self {
            cache: RefCell::new(Cache::default()),
            scaled: FxHashMap::default(),
            scaled_hits: FxHashSet::default(),
        }
    }

    pub fn load(
        &self,
        handle: &raster::Handle,
    ) -> Result<raster::Allocation, raster::Error> {
        let mut cache = self.cache.borrow_mut();
        let (image, _) = cache.allocate(handle)?;

        #[allow(unsafe_code)]
        Ok(unsafe {
            raster::allocate(handle, Size::new(image.width(), image.height()))
        })
    }

    pub fn dimensions(&self, handle: &raster::Handle) -> Option<Size<u32>> {
        let mut cache = self.cache.borrow_mut();
        let (image, _) = cache.allocate(handle).ok()?;

        Some(Size::new(image.width(), image.height()))
    }

    pub fn draw(
        &mut self,
        handle: &raster::Handle,
        filter_method: raster::FilterMethod,
        radii: [f32; 4],
        snap: bool,
        bounds: Rectangle,
        viewport: Rectangle,
        opacity: f32,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        transform: tiny_skia::Transform,
        clip_mask: Option<&tiny_skia::Mask>,
        clip_bounds: Rectangle,
    ) {
        let mut cache = self.cache.borrow_mut();

        let Ok((image, opaque)) = cache.allocate(handle) else {
            return;
        };

        let quality = match filter_method {
            raster::FilterMethod::Linear => tiny_skia::FilterQuality::Bilinear,
            raster::FilterMethod::Nearest => tiny_skia::FilterQuality::Nearest,
        };

        // A cropped widget positions the full bitmap behind a smaller viewport.
        if transform.kx == 0.0
            && transform.ky == 0.0
            && !bounds.is_within(&viewport)
        {
            if let Some(visible) = bounds.intersection(&viewport) {
                draw_rounded(
                    pixels, image, bounds, visible, radii, quality, opacity,
                    transform, clip_mask,
                );
            }
            return;
        }

        if transform.kx == 0.0
            && transform.ky == 0.0
            && transform.sx > 0.0
            && transform.sy > 0.0
        {
            let axis = |start: f32,
                        length: f32,
                        source: u32,
                        scale: f32,
                        offset: f32| {
                if snap {
                    let first = (start * scale + offset).round();
                    let last = ((start + length) * scale + offset).round();
                    (first as i32, (last - first) as u32)
                } else {
                    let stretch = length / source as f32;
                    let first = ((start / stretch).trunc() * stretch * scale
                        + offset)
                        .round();
                    (first as i32, (length * scale).round() as u32)
                }
            };
            let (x, width) = axis(
                bounds.x,
                bounds.width,
                image.width(),
                transform.sx,
                transform.tx,
            );
            let (y, height) = axis(
                bounds.y,
                bounds.height,
                image.height(),
                transform.sy,
                transform.ty,
            );
            if width == 0 || height == 0 {
                return;
            }
            if width.saturating_mul(height) <= SCALED_MAX_PIXELS {
                if radii == [0.0; 4]
                    && (width, height) == (image.width(), image.height())
                {
                    blit(
                        pixels,
                        x,
                        y,
                        image,
                        opaque,
                        opacity,
                        clip_bounds,
                        clip_mask,
                    );
                    return;
                }
                let scaled_radii = radii.map(|radius| radius * transform.sx);
                let key = (
                    handle.id(),
                    width,
                    height,
                    quality == tiny_skia::FilterQuality::Bilinear,
                    scaled_radii.map(f32::to_bits),
                );
                if !self.scaled.contains_key(&key) {
                    let Some(mut copy) = tiny_skia::Pixmap::new(width, height)
                    else {
                        return;
                    };
                    let resample = tiny_skia::Transform::from_scale(
                        width as f32 / image.width() as f32,
                        height as f32 / image.height() as f32,
                    );
                    if radii == [0.0; 4] {
                        copy.draw_pixmap(
                            0,
                            0,
                            image,
                            &tiny_skia::PixmapPaint {
                                quality,
                                ..Default::default()
                            },
                            resample,
                            None,
                        );
                    } else {
                        let bounds = Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: width as f32,
                            height: height as f32,
                        };
                        draw_rounded(
                            &mut copy.as_mut(),
                            image,
                            bounds,
                            bounds,
                            scaled_radii,
                            quality,
                            1.0,
                            tiny_skia::Transform::identity(),
                            None,
                        );
                    }
                    let opaque = copy
                        .data()
                        .chunks_exact(4)
                        .all(|pixel| pixel[3] == 255);
                    let _ = self.scaled.insert(key, (copy, opaque));
                }
                let _ = self.scaled_hits.insert(key);
                if let Some((copy, opaque)) = self.scaled.get(&key) {
                    blit(
                        pixels,
                        x,
                        y,
                        copy.as_ref(),
                        *opaque,
                        opacity,
                        clip_bounds,
                        clip_mask,
                    );
                }
                return;
            }
        }

        if radii != [0.0; 4] {
            draw_rounded(
                pixels, image, bounds, bounds, radii, quality, opacity,
                transform, clip_mask,
            );
            return;
        }

        let width_scale = bounds.width / image.width() as f32;
        let height_scale = bounds.height / image.height() as f32;

        let transform = transform.pre_scale(width_scale, height_scale);

        pixels.draw_pixmap(
            (bounds.x / width_scale) as i32,
            (bounds.y / height_scale) as i32,
            image,
            &tiny_skia::PixmapPaint {
                quality,
                opacity,
                ..Default::default()
            },
            transform,
            clip_mask,
        );
    }

    pub fn trim_cache(&mut self) {
        self.cache.borrow_mut().trim();
        let hits = &self.scaled_hits;
        self.scaled.retain(|key, _| hits.contains(key));
        self.scaled_hits.clear();
    }
}

fn draw_rounded(
    pixels: &mut tiny_skia::PixmapMut<'_>,
    image: tiny_skia::PixmapRef<'_>,
    bounds: Rectangle,
    visible: Rectangle,
    radii: [f32; 4],
    quality: tiny_skia::FilterQuality,
    opacity: f32,
    transform: tiny_skia::Transform,
    clip: Option<&tiny_skia::Mask>,
) {
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    let limit = visible.width.min(visible.height) * 0.5;
    let path = crate::engine::rounded_rectangle(
        visible,
        radii.map(|r| r.clamp(0.0, limit)),
    );
    let placement = tiny_skia::Transform::from_scale(
        bounds.width / image.width() as f32,
        bounds.height / image.height() as f32,
    )
    .post_translate(bounds.x, bounds.y);
    let paint = tiny_skia::Paint {
        shader: tiny_skia::Pattern::new(
            image,
            tiny_skia::SpreadMode::Pad,
            quality,
            opacity,
            placement,
        ),
        anti_alias: true,
        ..Default::default()
    };
    pixels.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        transform,
        clip,
    );
}

/// Copy the visible rows directly when an opaque image covers whole pixels. Blend partial coverage at the edges.
#[allow(clippy::too_many_arguments)]
fn blit(
    pixels: &mut tiny_skia::PixmapMut<'_>,
    x: i32,
    y: i32,
    pixmap: tiny_skia::PixmapRef<'_>,
    opaque: bool,
    opacity: f32,
    clip_bounds: Rectangle,
    clip_mask: Option<&tiny_skia::Mask>,
) {
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    let left = (clip_bounds.x.floor() as i32).max(x).max(0);
    let top = (clip_bounds.y.floor() as i32).max(y).max(0);
    let right = ((clip_bounds.x + clip_bounds.width).ceil() as i32)
        .min(x + width)
        .min(pixels.width() as i32);
    let bottom = ((clip_bounds.y + clip_bounds.height).ceil() as i32)
        .min(y + height)
        .min(pixels.height() as i32);
    if right <= left || bottom <= top {
        return;
    }
    let paint = tiny_skia::Paint {
        shader: tiny_skia::Pattern::new(
            pixmap,
            tiny_skia::SpreadMode::Pad,
            tiny_skia::FilterQuality::Nearest,
            opacity,
            tiny_skia::Transform::from_translate(x as f32, y as f32),
        ),
        ..tiny_skia::Paint::default()
    };
    let mut fill = |l: i32, t: i32, r: i32, b: i32| {
        if let Some(rect) =
            tiny_skia::Rect::from_ltrb(l as f32, t as f32, r as f32, b as f32)
        {
            pixels.fill_rect(
                rect,
                &paint,
                tiny_skia::Transform::identity(),
                clip_mask,
            );
        }
    };
    if !opaque || opacity < 1.0 {
        fill(left, top, right, bottom);
        return;
    }
    let (inner_left, inner_top, inner_right, inner_bottom) = match clip_mask {
        Some(_) => (
            (clip_bounds.x.ceil() as i32).max(left),
            (clip_bounds.y.ceil() as i32).max(top),
            ((clip_bounds.x + clip_bounds.width).floor() as i32).min(right),
            ((clip_bounds.y + clip_bounds.height).floor() as i32).min(bottom),
        ),
        None => (left, top, right, bottom),
    };
    if inner_right <= inner_left || inner_bottom <= inner_top {
        fill(left, top, right, bottom);
        return;
    }
    fill(left, top, right, inner_top);
    fill(left, inner_bottom, right, bottom);
    fill(left, inner_top, inner_left, inner_bottom);
    fill(inner_right, inner_top, right, inner_bottom);
    drop(fill);
    let row_bytes = ((inner_right - inner_left) * 4) as usize;
    let (source_stride, target_stride) =
        (width as usize * 4, pixels.width() as usize * 4);
    let source = pixmap.data();
    let target = pixels.data_mut();
    for row in inner_top..inner_bottom {
        let from =
            (row - y) as usize * source_stride + (inner_left - x) as usize * 4;
        let to = row as usize * target_stride + inner_left as usize * 4;
        target[to..to + row_bytes]
            .copy_from_slice(&source[from..from + row_bytes]);
    }
}

#[derive(Debug, Default)]
struct Cache {
    entries: FxHashMap<raster::Id, Option<Entry>>,
    hits: FxHashSet<raster::Id>,
    drawn: FxHashSet<raster::Id>,
    loaded_since_trim: usize,
}

impl Cache {
    pub fn allocate(
        &mut self,
        handle: &raster::Handle,
    ) -> Result<(tiny_skia::PixmapRef<'_>, bool), raster::Error> {
        let id = handle.id();

        if !self.entries.contains_key(&id) {
            if self.loaded_since_trim >= crate::UNDRAWN_MAX {
                let drawn = &self.drawn;
                self.entries.retain(|key, _| drawn.contains(key));
                self.hits.retain(|key| drawn.contains(key));
                self.loaded_since_trim = 0;
            }
            self.loaded_since_trim += 1;
        }

        if let hash_map::Entry::Vacant(entry) = self.entries.entry(id) {
            let image = match graphics::image::load(handle) {
                Ok(image) => image,
                Err(error) => {
                    let _ = entry.insert(None);

                    return Err(error);
                }
            };

            if image.width() == 0 || image.height() == 0 {
                return Err(raster::Error::Empty);
            }

            let mut buffer =
                vec![0u32; image.width() as usize * image.height() as usize];

            for (i, pixel) in image.pixels().enumerate() {
                let [r, g, b, a] = pixel.0;

                buffer[i] = bytemuck::cast(
                    tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply(),
                );
            }

            let opaque = buffer.iter().all(|pixel| pixel >> 24 == 0xFF);
            let _ = entry.insert(Some(Entry {
                width: image.width(),
                height: image.height(),
                pixels: buffer,
                opaque,
            }));
        }

        let _ = self.hits.insert(id);

        Ok(self
            .entries
            .get(&id)
            .unwrap()
            .as_ref()
            .map(|entry| {
                let pixmap = tiny_skia::PixmapRef::from_bytes(
                    bytemuck::cast_slice(&entry.pixels),
                    entry.width,
                    entry.height,
                )
                .expect("Build pixmap from image bytes");
                (pixmap, entry.opaque)
            })
            .expect("Image should be allocated"))
    }

    fn trim(&mut self) {
        self.entries.retain(|key, _| self.hits.contains(key));
        self.drawn = std::mem::take(&mut self.hits);
        self.loaded_since_trim = 0;
    }
}

#[derive(Debug)]
struct Entry {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    opaque: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapped_tiles_share_the_same_edge_at_fractional_scale() {
        let mut pipeline = Pipeline::new();
        let mut output = tiny_skia::Pixmap::new(40, 4).unwrap();
        let white = raster::Handle::from_rgba(1, 1, vec![255; 4]);
        for (x, width) in [(3.0, 9.0), (12.0, 7.0), (19.0, 8.0)] {
            pipeline.draw(
                &white,
                raster::FilterMethod::Nearest,
                [0.0; 4],
                true,
                Rectangle {
                    x,
                    y: 0.0,
                    width,
                    height: 3.0,
                },
                Rectangle {
                    x,
                    y: 0.0,
                    width,
                    height: 3.0,
                },
                1.0,
                &mut output.as_mut(),
                tiny_skia::Transform::from_scale(1.25, 1.25),
                None,
                Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: 40.0,
                    height: 4.0,
                },
            );
        }
        for x in 0..40 {
            let expected = if (4..34).contains(&x) { 255 } else { 0 };
            assert_eq!(
                output.pixel(x, 1).unwrap().alpha(),
                expected,
                "pixel {x}"
            );
        }
    }

    #[test]
    fn images_loaded_while_nothing_is_drawn_stay_bounded() {
        let mut cache = Cache::default();
        for _ in 0..4 * crate::UNDRAWN_MAX {
            let handle = raster::Handle::from_rgba(1, 1, vec![0u8; 4]);
            assert!(cache.allocate(&handle).is_ok());
        }
        assert!(cache.entries.len() <= crate::UNDRAWN_MAX);
        assert!(cache.hits.len() <= crate::UNDRAWN_MAX);
    }

    #[test]
    fn the_last_drawn_frames_images_outlive_the_undrawn_flush() {
        let mut cache = Cache::default();
        let kept: Vec<raster::Handle> = (0..10)
            .map(|_| raster::Handle::from_rgba(1, 1, vec![0u8; 4]))
            .collect();
        for handle in &kept {
            assert!(cache.allocate(handle).is_ok());
        }
        cache.trim();
        for _ in 0..4 * crate::UNDRAWN_MAX {
            let _ =
                cache.allocate(&raster::Handle::from_rgba(1, 1, vec![0u8; 4]));
        }
        assert!(
            kept.iter()
                .all(|handle| cache.entries.contains_key(&handle.id()))
        );
    }

    #[test]
    fn a_blitted_image_lands_where_the_pipeline_puts_it() {
        let (w, h) = (6u32, 5u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i * 9) as u8, 200 - i as u8, 77, 255])
            .collect();
        let handle = raster::Handle::from_rgba(w, h, rgba);
        let mut cache = Cache::default();
        let (image, _) = cache.allocate(&handle).unwrap();
        for (x, y) in [(10.0, 4.0), (10.5, 4.5), (10.7, 3.2), (11.2, 6.9)] {
            let bounds = Rectangle {
                x,
                y,
                width: w as f32,
                height: h as f32,
            };
            let full = Rectangle {
                x: 0.0,
                y: 0.0,
                width: 32.0,
                height: 32.0,
            };
            let mut fast = tiny_skia::Pixmap::new(32, 32).unwrap();
            let mut pipeline = Pipeline::new();
            pipeline.draw(
                &handle,
                raster::FilterMethod::Linear,
                [0.0; 4],
                false,
                bounds,
                bounds,
                1.0,
                &mut fast.as_mut(),
                tiny_skia::Transform::identity(),
                None,
                full,
            );
            let mut slow = tiny_skia::Pixmap::new(32, 32).unwrap();
            let paint = tiny_skia::PixmapPaint {
                quality: tiny_skia::FilterQuality::Bilinear,
                ..Default::default()
            };
            slow.draw_pixmap(
                x as i32,
                y as i32,
                image,
                &paint,
                tiny_skia::Transform::identity(),
                None,
            );
            assert_eq!(fast.data(), slow.data(), "at {x}, {y}");
        }
    }
}

#[cfg(test)]
mod rounded_image_tests {
    use super::*;

    #[test]
    fn rounded_images_keep_their_own_cached_corners() {
        let handle = raster::Handle::from_rgba(16, 16, vec![255; 16 * 16 * 4]);
        let mut pipeline = Pipeline::new();
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
        };
        for radius in [6.0, 0.0, 3.0, 6.0] {
            let mut dest = tiny_skia::Pixmap::new(16, 16).unwrap();
            pipeline.draw(
                &handle,
                raster::FilterMethod::Linear,
                [radius; 4],
                true,
                bounds,
                bounds,
                1.0,
                &mut dest.as_mut(),
                tiny_skia::Transform::identity(),
                None,
                bounds,
            );
            assert_eq!(dest.pixel(8, 0).unwrap().alpha(), 255);
            if radius == 0.0 {
                assert_eq!(dest.pixel(0, 0).unwrap().alpha(), 255);
            } else {
                assert!(dest.pixel(0, 0).unwrap().alpha() < 32);
                assert!(
                    dest.pixels()
                        .iter()
                        .any(|pixel| (1..255).contains(&pixel.alpha()))
                );
            }
        }
    }
}
