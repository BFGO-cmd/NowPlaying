use std::collections::HashMap;

use eframe::egui::Color32;
use image::DynamicImage;

#[derive(Debug, Clone, Copy)]
pub struct WidgetTheme {
    pub bg_primary: Color32,
    pub bg_secondary: Color32,
    pub border: Color32,
    pub accent: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub button_bg: Color32,
    pub button_hover: Color32,
    pub progress_track: Color32,
}

impl Default for WidgetTheme {
    fn default() -> Self {
        Self {
            bg_primary: Color32::from_rgb(24, 26, 32),
            bg_secondary: Color32::from_rgb(33, 36, 46),
            border: Color32::from_rgb(52, 56, 68),
            accent: Color32::from_rgb(110, 175, 255),
            text_primary: Color32::from_rgb(245, 247, 252),
            text_secondary: Color32::from_rgb(168, 176, 192),
            button_bg: Color32::from_rgb(40, 44, 54),
            button_hover: Color32::from_rgb(56, 61, 74),
            progress_track: Color32::from_rgb(48, 52, 64),
        }
    }
}

impl WidgetTheme {
    /// Extracts a cohesive adaptive UI theme from the track's album cover.
    pub fn from_image(img: &DynamicImage) -> Self {
        let small = img.resize(48, 48, image::imageops::FilterType::Triangle).to_rgba8();

        let mut vibrant_buckets: HashMap<(u8, u8, u8), (f64, f64, f64, f64)> = HashMap::new();
        let mut fallback_buckets: HashMap<(u8, u8, u8), (f64, f64, f64, f64)> = HashMap::new();

        let mut total_luma = 0.0_f64;
        let mut pixel_count = 0.0_f64;

        for px in small.pixels() {
            let [r, g, b, a] = px.0;
            if a < 128 {
                continue;
            }

            let rf = r as f64 / 255.0;
            let gf = g as f64 / 255.0;
            let bf = b as f64 / 255.0;
            let (_, s, l) = rgb_to_hsl(rf, gf, bf);

            total_luma += relative_luminance(rf, gf, bf);
            pixel_count += 1.0;

            // Quantize to 16 levels per channel (4-bit)
            let key = (r >> 4, g >> 4, b >> 4);

            // Always accumulate fallback histogram
            let fb = fallback_buckets.entry(key).or_insert((0.0, 0.0, 0.0, 0.0));
            fb.0 += 1.0;
            fb.1 += r as f64;
            fb.2 += g as f64;
            fb.3 += b as f64;

            // Prefer colorful, non-extreme pixels for the dominant accent
            if s > 0.18 && l > 0.08 && l < 0.92 {
                let l_factor = (1.0 - (l - 0.5).abs() * 1.35).max(0.15);
                let weight = 1.0 + s * 4.5 * l_factor;
                let entry = vibrant_buckets.entry(key).or_insert((0.0, 0.0, 0.0, 0.0));
                entry.0 += weight;
                entry.1 += r as f64 * weight;
                entry.2 += g as f64 * weight;
                entry.3 += b as f64 * weight;
            }
        }

        if pixel_count == 0.0 {
            return Self::default();
        }

        let avg_luma = total_luma / pixel_count;

        let dominant = pick_best_bucket(&vibrant_buckets)
            .or_else(|| pick_best_bucket(&fallback_buckets))
            .unwrap_or((110, 175, 255));

        Self::from_dominant_rgb(dominant, avg_luma)
    }

    pub fn from_dominant_rgb(rgb: (u8, u8, u8), avg_luma: f64) -> Self {
        let (h, s, _l) = rgb_to_hsl(
            rgb.0 as f64 / 255.0,
            rgb.1 as f64 / 255.0,
            rgb.2 as f64 / 255.0,
        );

        // If the cover is predominantly bright/pastel, use a refined light-tinted card;
        // otherwise use a rich deep-tinted dark card.
        let is_light_theme = avg_luma > 0.68;

        if is_light_theme {
            let bg_s = (s * 0.28).clamp(0.04, 0.26);
            let (br1, bg1, bb1) = hsl_to_rgb(h, bg_s, 0.94);
            let (br2, bg2, bb2) = hsl_to_rgb(h, (bg_s * 1.25).clamp(0.06, 0.34), 0.89);
            let (ar, ag, ab) = hsl_to_rgb(h, s.clamp(0.45, 0.82), 0.38);
            let (bdr, bdg, bdb) = hsl_to_rgb(h, bg_s, 0.78);
            let (btn_r, btn_g, btn_b) = hsl_to_rgb(h, bg_s, 0.86);
            let (btnh_r, btnh_g, btnh_b) = hsl_to_rgb(h, bg_s, 0.79);
            let (tr_r, tr_g, tr_b) = hsl_to_rgb(h, bg_s, 0.82);

            Self {
                bg_primary: Color32::from_rgb(br1, bg1, bb1),
                bg_secondary: Color32::from_rgb(br2, bg2, bb2),
                border: Color32::from_rgb(bdr, bdg, bdb),
                accent: Color32::from_rgb(ar, ag, ab),
                text_primary: Color32::from_rgb(22, 24, 30),
                text_secondary: Color32::from_rgb(82, 88, 102),
                button_bg: Color32::from_rgb(btn_r, btn_g, btn_b),
                button_hover: Color32::from_rgb(btnh_r, btnh_g, btnh_b),
                progress_track: Color32::from_rgb(tr_r, tr_g, tr_b),
            }
        } else {
            let bg_s = (s * 0.42).clamp(0.06, 0.40);
            let (br1, bg1, bb1) = hsl_to_rgb(h, bg_s, 0.13);
            let (br2, bg2, bb2) = hsl_to_rgb(h, (bg_s * 1.15).clamp(0.08, 0.48), 0.18);
            let accent_s = if s < 0.12 { 0.08 } else { s.clamp(0.48, 0.88) };
            let (ar, ag, ab) = hsl_to_rgb(h, accent_s, 0.64);
            let (bdr, bdg, bdb) = hsl_to_rgb(h, bg_s, 0.25);
            let (btn_r, btn_g, btn_b) = hsl_to_rgb(h, bg_s, 0.21);
            let (btnh_r, btnh_g, btnh_b) = hsl_to_rgb(h, bg_s, 0.28);
            let (tr_r, tr_g, tr_b) = hsl_to_rgb(h, bg_s, 0.24);
            let (ts_r, ts_g, ts_b) = hsl_to_rgb(h, (bg_s * 0.4).min(0.18), 0.72);

            Self {
                bg_primary: Color32::from_rgb(br1, bg1, bb1),
                bg_secondary: Color32::from_rgb(br2, bg2, bb2),
                border: Color32::from_rgb(bdr, bdg, bdb),
                accent: Color32::from_rgb(ar, ag, ab),
                text_primary: Color32::from_rgb(245, 247, 252),
                text_secondary: Color32::from_rgb(ts_r, ts_g, ts_b),
                button_bg: Color32::from_rgb(btn_r, btn_g, btn_b),
                button_hover: Color32::from_rgb(btnh_r, btnh_g, btnh_b),
                progress_track: Color32::from_rgb(tr_r, tr_g, tr_b),
            }
        }
    }

    pub fn lerp(&self, target: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            bg_primary: lerp_color(self.bg_primary, target.bg_primary, t),
            bg_secondary: lerp_color(self.bg_secondary, target.bg_secondary, t),
            border: lerp_color(self.border, target.border, t),
            accent: lerp_color(self.accent, target.accent, t),
            text_primary: lerp_color(self.text_primary, target.text_primary, t),
            text_secondary: lerp_color(self.text_secondary, target.text_secondary, t),
            button_bg: lerp_color(self.button_bg, target.button_bg, t),
            button_hover: lerp_color(self.button_hover, target.button_hover, t),
            progress_track: lerp_color(self.progress_track, target.progress_track, t),
        }
    }
}

fn pick_best_bucket(buckets: &HashMap<(u8, u8, u8), (f64, f64, f64, f64)>) -> Option<(u8, u8, u8)> {
    buckets
        .values()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|v| v.0 > 0.0)
        .map(|&(w, r, g, b)| {
            (
                (r / w).round().clamp(0.0, 255.0) as u8,
                (g / w).round().clamp(0.0, 255.0) as u8,
                (b / w).round().clamp(0.0, 255.0) as u8,
            )
        })
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp_u8 = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        lerp_u8(a.r(), b.r()),
        lerp_u8(a.g(), b.g()),
        lerp_u8(a.b(), b.b()),
        lerp_u8(a.a(), b.a()),
    )
}

fn relative_luminance(r: f64, g: f64, b: f64) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;

    if (max - min).abs() < 1e-6 {
        return (0.0, 0.0, l);
    }

    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };

    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;

    (h, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    if s.abs() < 1e-6 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return (v, v, v);
    }

    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;

    let hue_to_rgb = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };

    let r = (hue_to_rgb(h + 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (hue_to_rgb(h) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (hue_to_rgb(h - 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8;
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn vibrant_red_cover_creates_dark_red_theme() {
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
            16,
            16,
            Rgba([210, 35, 45, 255]),
        ));
        let theme = WidgetTheme::from_image(&img);
        assert!(theme.accent.r() > theme.accent.b());
        assert!(theme.bg_secondary.r() > theme.bg_secondary.b());
        assert!(theme.text_primary.r() > 200);
    }

    #[test]
    fn bright_white_cover_creates_light_theme() {
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
            16,
            16,
            Rgba([245, 245, 248, 255]),
        ));
        let theme = WidgetTheme::from_image(&img);
        assert!(theme.bg_primary.r() > 200);
        assert!(theme.text_primary.r() < 50);
    }
}
