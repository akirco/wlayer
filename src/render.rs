//! Pixel rendering: background effects, rounded corners, and glyph blending.

use cosmic_text::Color;
use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::reexports::client::protocol::wl_shm;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;

use crate::config::{Effect, PAD_X};
use crate::overlay::Overlay;

/// Signed distance to a rounded rectangle (negative inside)
fn rounded_rect_sdf(x: u32, y: u32, width: u32, height: u32, radius: f32) -> f32 {
    let half_w = width as f32 * 0.5;
    let half_h = height as f32 * 0.5;

    let radius = radius.min(half_w).min(half_h);

    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;

    let qx = (px - half_w).abs() - (half_w - radius);
    let qy = (py - half_h).abs() - (half_h - radius);

    let ox = qx.max(0.0);
    let oy = qy.max(0.0);

    // Only the corner region (outside both edges) needs sqrt
    let corner = if ox > 0.0 && oy > 0.0 {
        (ox * ox + oy * oy).sqrt()
    } else {
        ox.max(oy)
    };
    corner + qx.max(qy).min(0.0) - radius
}

/// Coverage of one pixel inside a rounded rectangle (0.0..=1.0)
fn rounded_rect_coverage(x: u32, y: u32, width: u32, height: u32, radius: f32) -> f32 {
    if radius <= 0.0 {
        return 1.0;
    }

    (0.5 - rounded_rect_sdf(x, y, width, height, radius)).clamp(0.0, 1.0)
}

/// 256x256 tileable paper texture: multi-octave noise + short fibers.
pub fn paper_texture() -> Vec<u8> {
    const N: usize = 256;
    let mut tex = vec![0u8; N * N];
    let hash = |i: usize, j: usize| {
        let mut h = (i as u32)
            .wrapping_mul(374_761_393)
            .wrapping_add((j as u32).wrapping_mul(668_265_263));
        h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
        ((h ^ (h >> 16)) & 0xFFFF) as f32 / 65_535.0
    };
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let noise = |x: usize, y: usize, cells: usize| {
        let cell = N / cells;
        let fx = x as f32 / cell as f32;
        let fy = y as f32 / cell as f32;
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let tx = smooth(fx - x0 as f32);
        let ty = smooth(fy - y0 as f32);
        let h = |i: usize, j: usize| hash(i % cells, j % cells);
        let top = h(x0, y0) * (1.0 - tx) + h(x0 + 1, y0) * tx;
        let bottom = h(x0, y0 + 1) * (1.0 - tx) + h(x0 + 1, y0 + 1) * tx;
        top * (1.0 - ty) + bottom * ty
    };

    for y in 0..N {
        for x in 0..N {
            let v = 0.40 * noise(x, y, 8)
                + 0.30 * noise(x, y, 16)
                + 0.20 * noise(x, y, 32)
                + 0.10 * noise(x, y, 64);
            tex[y * N + x] = (v * 255.0) as u8;
        }
    }

    // Short fibers: random direction, wrapped at the edges to keep the texture tileable
    let mut seed = 0x1234_5678u32;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..260 {
        let x0 = (rnd() as usize) % N;
        let y0 = (rnd() as usize) % N;
        let len = 8 + (rnd() as usize) % 44;
        let slope = (rnd() % 3) as i32 - 1;
        let light = rnd() & 1 == 0;
        for i in 0..len {
            let x = (x0 + i) % N;
            let y = (y0 as i32 + (i as i32 * slope) / 10).rem_euclid(N as i32) as usize;
            let idx = y * N + x;
            tex[idx] = if light {
                tex[idx].saturating_add(14)
            } else {
                tex[idx].saturating_sub(14)
            };
        }
    }
    tex
}

/// Apply coverage to a premultiplied ARGB pixel
fn scale_premul_argb(pixel: u32, coverage: f32) -> u32 {
    let scale = |value: u32| (value as f32 * coverage).round() as u32;

    let a = scale((pixel >> 24) & 0xFF);
    let r = scale((pixel >> 16) & 0xFF);
    let g = scale((pixel >> 8) & 0xFF);
    let b = scale(pixel & 0xFF);

    (a << 24) | (r << 16) | (g << 8) | b
}

/// Premultiplied alpha ARGB8888
pub fn premul_argb((r, g, b): (u8, u8, u8), alpha: u8) -> u32 {
    let a = u32::from(alpha);
    (a << 24)
        | ((u32::from(r) * a / 255) << 16)
        | ((u32::from(g) * a / 255) << 8)
        | (u32::from(b) * a / 255)
}

/// Premultiplied-alpha over blending (wl_shm ARGB8888).
pub fn blend(dst: u32, a: u8, r: u8, g: u8, b: u8) -> u32 {
    let a = u32::from(a);
    // Opaque sources overwrite directly; many glyph strokes hit this
    if a == 255 {
        return (255 << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    }
    let inv = 255 - a;
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let out_a = a + da * inv / 255;
    let out_r = u32::from(r) * a / 255 + dr * inv / 255;
    let out_g = u32::from(g) * a / 255 + dg * inv / 255;
    let out_b = u32::from(b) * a / 255 + db * inv / 255;
    (out_a.min(255) << 24) | (out_r.min(255) << 16) | (out_g.min(255) << 8) | out_b.min(255)
}

pub fn add_rounded_region(region: &Region, width: u32, height: u32, radius: u32) {
    let r = radius.min(width.min(height) / 2) as f32;

    for y in 0..height {
        let py = y as f32 + 0.5;

        let dy = if py < r {
            r - py
        } else if py > height as f32 - r {
            py - (height as f32 - r)
        } else {
            0.0
        };

        let inset = if dy > 0.0 {
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        };

        let left = (inset - 0.5).ceil().max(0.0) as i32;
        let row_width = width as i32 - left * 2;

        if row_width > 0 {
            region.add(left, y as i32, row_width, 1);
        }
    }
}

impl Overlay {
    /// Draw text into the ARGB buffer and commit. The whole surface is one translucent subtitle bar.
    pub(crate) fn draw(&mut self) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }
        let (pw, ph) = (self.px(self.width), self.px(self.height));
        let (w, h) = (pw as i32, ph as i32);
        // Current opacity; 0 makes the whole frame transparent
        let fade = if self.text.is_empty() {
            0.0
        } else {
            self.fade.clamp(0.0, 1.0)
        };
        // Shape first, then borrow the pool (shape needs &mut self)
        let (lines, line_h) = if fade <= 0.0 {
            (0.0, 0.0)
        } else {
            self.shape(pw)
        };

        // Scroll when content exceeds the bar; follow new content by default
        let scale_px = self.scale.max(1) as f32;
        let pad_y_px = self.pad_y() * scale_px;
        let content_h = lines * line_h;
        let area_h = (ph as f32 - 2.0 * pad_y_px).max(1.0);
        let max_scroll = (content_h - area_h).max(0.0);
        if fade > 0.0 && self.follow {
            self.scroll = max_scroll as i32;
        }
        self.scroll = self.scroll.clamp(0, max_scroll as i32);
        let y_off = if content_h <= area_h {
            ((ph as f32 - content_h) / 2.0) as i32
        } else {
            pad_y_px as i32 - self.scroll
        };

        let need = (w * h * 4) as usize;
        if self.pool.as_ref().is_none_or(|p| p.len() < need) {
            let Ok(pool) = SlotPool::new(need, &self.shm) else {
                return;
            };
            self.pool = Some(pool);
        }
        let Some(pool) = self.pool.as_mut() else {
            return;
        };
        let Ok((buffer, canvas)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else {
            return;
        };

        let pixels: &mut [u32] = bytemuck::cast_slice_mut(canvas);
        let scale = self.scale.max(1) as u32;
        let radius = (self.cfg.radius as f32 * scale as f32).min(pw.min(ph) as f32 * 0.5);
        if fade <= 0.0 {
            pixels.fill(0);
        } else {
            // strength 0 is equivalent to none; skip the effect branch outside the loop
            let effect = if self.cfg.effect_strength > 0.0 {
                self.cfg.effect
            } else {
                Effect::None
            };
            let strength = self.cfg.effect_strength;
            let paper = &self.paper;
            let bar = self.bar_argb;
            let bar_faded = scale_premul_argb(bar, fade);
            // Only the four corners are affected; all other pixels have coverage 1
            let corner = radius.ceil() as u32;
            let x_inner = corner..pw.saturating_sub(corner);
            let y_inner = corner..ph.saturating_sub(corner);
            let inv_ph = 1.0 / ph.max(1) as f32;
            let scale_f = scale as f32;
            let row_len = pw as usize;

            for (y, row) in pixels.chunks_exact_mut(row_len).enumerate() {
                let yu = y as u32;
                let in_y = y_inner.contains(&yu);
                let tex_row = ((yu / scale) as usize & 0xFF) * 256;

                // Per-row constants for glass, avoiding per-pixel powf
                let t = yu as f32 * inv_ph;
                let rim = 70.0 * (1.0 - t * 0.35);
                let top = if effect == Effect::Glass {
                    (1.0 - t).powf(1.6) * 26.0
                } else {
                    0.0
                };
                let dark_row = ((t - 0.72) / 0.28).clamp(0.0, 1.0) * 16.0;
                let edge_y = (yu as f32 + 0.5).min(ph as f32 - yu as f32 - 0.5);

                // Skip per-pixel margin math when a whole straight-edge row is interior
                let row_interior = in_y && (pw as usize) > 2 * corner as usize;
                let line_k = fade * strength;
                let mut x = 0usize;
                while x < row.len() {
                    let xu = x as u32;
                    let interior = row_interior || x_inner.contains(&xu);
                    // The texture repeats every scale pixels, so one sample fills a run; solid colors fill a row
                    let run = if effect != Effect::None && interior && scale > 1 {
                        ((x + scale as usize) / scale as usize * scale as usize - x)
                            .min(row.len() - x)
                    } else if effect == Effect::None && row_interior {
                        row.len() - x
                    } else {
                        1
                    };
                    let coverage = if interior {
                        1.0
                    } else {
                        rounded_rect_coverage(xu, yu, pw, ph, radius)
                    };
                    let mut px = if coverage >= 1.0 {
                        bar_faded
                    } else {
                        scale_premul_argb(bar, coverage * fade)
                    };
                    // Interior pixels always have coverage 1; only corners need per-pixel scaling
                    let k = if coverage >= 1.0 {
                        line_k
                    } else {
                        coverage * line_k
                    };

                    match effect {
                        Effect::None => {}
                        Effect::Paper => {
                            // Slight warm tint + light/dark grain to mimic paper fibers
                            let n =
                                f32::from(paper[tex_row + ((x / scale as usize) & 0xFF)]) / 255.0;
                            px = blend(px, (12.0 * k) as u8, 232, 224, 205);
                            let grain = (n - 0.5) * 2.0;
                            let ga = (grain.abs() * 34.0 * k) as u8;
                            if ga > 0 {
                                px = if grain > 0.0 {
                                    blend(px, ga, 255, 252, 240)
                                } else {
                                    blend(px, ga, 22, 18, 14)
                                };
                            }
                        }
                        Effect::Glass => {
                            let n =
                                f32::from(paper[tex_row + ((x / scale as usize) & 0xFF)]) / 255.0;
                            // Top highlight + a soft noise-warped sheen band
                            let mut a = top;
                            let band = 1.0 - ((t + (n - 0.5) * 0.10 - 0.24) / 0.11).abs();
                            if band > 0.0 {
                                a += band * band * 20.0;
                            }
                            // ~1.5 logical px bright rim; use a cheap edge-distance approximation inside
                            let edge_x = (xu as f32 + 0.5).min(pw as f32 - xu as f32 - 0.5);
                            let inner = if interior {
                                (edge_x.min(edge_y) - 1.5 * scale_f + 0.5).clamp(0.0, 1.0)
                            } else {
                                let dist = rounded_rect_sdf(xu, yu, pw, ph, radius);
                                (0.5 - (dist + 1.5 * scale_f)).clamp(0.0, 1.0)
                            };
                            a += (coverage - inner).max(0.0) * rim;
                            let a = (a * k).min(255.0) as u8;
                            if a > 0 {
                                px = blend(px, a, 255, 255, 255);
                            }
                            // Slightly darken the bottom
                            let dark = dark_row * k;
                            if dark > 0.5 {
                                px = blend(px, dark as u8, 8, 10, 14);
                            }
                        }
                    }

                    if run == 1 {
                        row[x] = px;
                    } else {
                        // fill usually lowers to a single memset
                        row[x..x + run].fill(px);
                    }
                    x += run;
                }
            }
        }

        if fade > 0.0 && !self.text.is_empty() {
            let pad = (PAD_X * self.scale.max(1) as f32) as i32;
            let color = Color::rgb(self.font_rgb.0, self.font_rgb.1, self.font_rgb.2);
            let (dw, dh) = (w, h);
            let pixels: &mut [u32] = pixels;
            self.text_buffer.draw(
                &mut self.font_system,
                &mut self.swash,
                color,
                |x, y, gw, gh, color| {
                    let a = color.a();
                    if a == 0 {
                        return;
                    }
                    let x0 = x + pad;
                    let y0 = y + y_off;
                    let r = radius.ceil() as i32;
                    // Skip per-pixel SDF when the whole glyph rect is inside the straight edges
                    let full = (x0 >= r && x0 + gw as i32 <= dw - r)
                        || (y0 >= r && y0 + gh as i32 <= dh - r);
                    for gy in 0..gh as i32 {
                        let py = y0 + gy;
                        if py < 0 || py >= dh {
                            continue;
                        }
                        for gx in 0..gw as i32 {
                            let px = x0 + gx;
                            if px < 0 || px >= dw {
                                continue;
                            }
                            let coverage = if full {
                                1.0
                            } else {
                                rounded_rect_coverage(
                                    px as u32, py as u32, dw as u32, dh as u32, radius,
                                )
                            };

                            let alpha = (f32::from(a) * coverage * fade).round() as u8;

                            if alpha == 0 {
                                continue;
                            }

                            let i = (py * dw + px) as usize;

                            pixels[i] = blend(pixels[i], alpha, color.r(), color.g(), color.b());
                        }
                    }
                },
            );
        }

        // Draw a small scrollbar in the right padding when content overflows
        if fade > 0.0 && self.cfg.scrollbar && max_scroll > 0.5 {
            let track_top = pad_y_px;
            let track_h = area_h.max(1.0);
            let thumb_h = (track_h * area_h / content_h.max(1.0))
                .max(16.0 * scale_px)
                .min(track_h);
            let pos = (self.scroll as f32 / max_scroll).clamp(0.0, 1.0);
            let thumb_y = track_top + (track_h - thumb_h) * pos;
            let sb_w = (4.0 * scale_px).max(3.0);
            let sb_x = (pw as f32 - 12.0 * scale_px).max(0.0);
            let alpha = (150.0 * fade).clamp(0.0, 255.0) as u8;

            if alpha > 0 {
                let x0 = sb_x as u32;
                let x1 = ((sb_x + sb_w) as u32).min(pw);
                let y0 = thumb_y as u32;
                let y1 = ((thumb_y + thumb_h) as u32).min(ph);
                let (sr, sg, sb) = self.font_rgb;
                let r = sb_w * 0.5;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let cov = rounded_rect_coverage(
                            xx - x0,
                            yy - y0,
                            (x1 - x0).max(1),
                            (y1 - y0).max(1),
                            r,
                        );
                        let a = (f32::from(alpha) * cov) as u8;
                        if a == 0 {
                            continue;
                        }
                        let i = (yy * pw + xx) as usize;
                        pixels[i] = blend(pixels[i], a, sr, sg, sb);
                    }
                }
            }
        }

        // Even a fully transparent frame must clear the blur region, or the background stays blurred after hiding.
        // Use an empty region instead of None: some compositors (Hyprland) ignore NULL and keep the blur.
        if let Some(effect) = &self.effect {
            if fade <= 0.0 {
                if self.blur_on {
                    let empty = Region::new(&self.compositor).ok();
                    effect.set_blur_region(empty.as_ref().map(|r| r.wl_region()));
                    self.blur_region = empty;
                    self.blur_on = false;
                }
            } else if !self.blur_on
                && let Ok(region) = Region::new(&self.compositor)
            {
                add_rounded_region(&region, self.width, self.height, self.cfg.radius);
                effect.set_blur_region(Some(region.wl_region()));
                self.blur_region = Some(region);
                self.blur_on = true;
            }
        }

        self.layer.wl_surface().damage_buffer(0, 0, w, h);
        let _ = buffer.attach_to(self.layer.wl_surface());
        self.layer.commit();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn premul_argb_is_premultiplied() {
        assert_eq!(premul_argb((255, 255, 255), 255), 0xFFFF_FFFF);
        assert_eq!(premul_argb((255, 0, 0), 128), (128 << 24) | (128 << 16));
        assert_eq!(premul_argb((0, 0, 0), 0), 0);
    }

    #[test]
    fn blend_opaque_replaces_destination() {
        let dst = premul_argb((10, 20, 30), 255);
        assert_eq!(
            blend(dst, 255, 200, 100, 50),
            premul_argb((200, 100, 50), 255)
        );
    }

    #[test]
    fn blend_transparent_keeps_destination() {
        let dst = premul_argb((10, 20, 30), 255);
        assert_eq!(blend(dst, 0, 200, 100, 50), dst);
    }

    #[test]
    fn rounded_rect_coverage_center_and_outside() {
        // Fully inside: coverage 1
        assert_eq!(rounded_rect_coverage(50, 50, 100, 100, 10.0), 1.0);
        // Radius 0 is a plain rectangle
        assert_eq!(rounded_rect_coverage(0, 0, 100, 100, 0.0), 1.0);
        // Far outside: coverage 0
        assert_eq!(rounded_rect_coverage(200, 200, 100, 100, 10.0), 0.0);
        // Top-left corner pixel is only partially covered
        let c = rounded_rect_coverage(0, 0, 100, 100, 10.0);
        assert!((0.0..1.0).contains(&c), "corner coverage was {c}");
    }

    #[test]
    fn paper_texture_is_tileable_size_and_not_flat() {
        let tex = paper_texture();
        assert_eq!(tex.len(), 256 * 256);
        let min = tex.iter().copied().min().unwrap();
        let max = tex.iter().copied().max().unwrap();
        assert!(max - min > 32, "texture looks flat: {min}..{max}");
    }
}
