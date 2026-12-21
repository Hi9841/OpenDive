use crate::config::CaptureConfig;
use crate::zdr::{EphemeralBuffer, PrivacyShield, Rect, ZdrAuditLedger};
use anyhow::{Context, Result};
use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use jpeg_encoder::{ColorType, Encoder};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub use crate::cua::CuaDesktop as NativeScreenCapturer;

pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: EphemeralBuffer,
    pub captured_at: Instant,
}

pub struct EncodedFrame {
    pub jpeg: EphemeralBuffer,
    pub width: u32,
    pub height: u32,
    pub screen_width: u32,
    pub screen_height: u32,
    pub roi: Option<Rect>,
    pub changed_ratio: f32,
    pub redacted_regions: usize,
    pub capture_ms: f64,
    pub redact_ms: f64,
    pub resize_ms: f64,
    pub diff_ms: f64,
    pub encode_ms: f64,
}

#[derive(Debug, Clone)]
pub struct DiffResult {
    pub changed_tiles: usize,
    pub total_tiles: usize,
    pub changed_ratio: f32,
    pub dirty_rect: Option<Rect>,
    pub is_unchanged: bool,
}

pub trait ScreenCapturer: Send {
    fn capture_rgba(&mut self, zeroize: bool, ledger: Option<Arc<ZdrAuditLedger>>)
        -> Result<RawFrame>;
    fn input_driver(&self) -> Option<Arc<dyn crate::input::InputDriver>> { None }
    fn screen_size(&self) -> (u32, u32);
}

/// Fast tile-based perceptual delta differ.
/// Computes 64-bit tile hashes over strided pixels in microseconds to:
/// 1) Skip identical frames completely.
/// 2) Detect UI animation settle dynamically (no blind sleeps).
/// 3) Compute a tight dirty bounding box for optional ROI crops.
pub struct TileDiffer {
    tile_size: u32,
    prev_hashes: Vec<u64>,
    prev_dims: (u32, u32),
}

impl TileDiffer {
    pub fn new(tile_size: u32) -> Self {
        Self {
            tile_size: tile_size.max(8),
            prev_hashes: Vec::new(),
            prev_dims: (0, 0),
        }
    }

    pub fn reset(&mut self) {
        self.prev_hashes.clear();
        self.prev_dims = (0, 0);
    }

    pub fn diff_rgba(&mut self, rgba: &[u8], width: u32, height: u32, threshold: f32) -> DiffResult {
        let cols = width.div_ceil(self.tile_size);
        let rows = height.div_ceil(self.tile_size);
        let total_tiles = (cols * rows) as usize;
        let mut hashes = vec![0u64; total_tiles];
        let stride = width as usize * 4;

        // Sample every 2nd pixel in X and Y within each tile for ~4x speed while still
        // catching 2px cursor/caret/text changes reliably.
        for ty in 0..rows {
            let y0 = ty * self.tile_size;
            let y1 = (y0 + self.tile_size).min(height);
            for tx in 0..cols {
                let x0 = tx * self.tile_size;
                let x1 = (x0 + self.tile_size).min(width);
                let mut h: u64 = 0xcbf29ce484222325;
                let mut y = y0;
                while y < y1 {
                    let row_off = y as usize * stride;
                    let mut x = x0;
                    while x < x1 {
                        let off = row_off + x as usize * 4;
                        // Quantize lower 2 bits so minor dithering/noise doesn't trigger false diffs.
                        let r = (rgba[off] >> 2) as u64;
                        let g = (rgba[off + 1] >> 2) as u64;
                        let b = (rgba[off + 2] >> 2) as u64;
                        let packed = (r << 12) | (g << 6) | b;
                        h ^= packed;
                        h = h.wrapping_mul(0x100000001b3);
                        x += 2;
                    }
                    y += 2;
                }
                hashes[(ty * cols + tx) as usize] = h;
            }
        }

        if self.prev_dims != (width, height) || self.prev_hashes.len() != total_tiles {
            self.prev_hashes = hashes;
            self.prev_dims = (width, height);
            return DiffResult {
                changed_tiles: total_tiles,
                total_tiles,
                changed_ratio: 1.0,
                dirty_rect: Some(Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                }),
                is_unchanged: false,
            };
        }

        let mut changed_tiles = 0usize;
        let mut min_tx = cols;
        let mut min_ty = rows;
        let mut max_tx = 0u32;
        let mut max_ty = 0u32;

        for ty in 0..rows {
            for tx in 0..cols {
                let idx = (ty * cols + tx) as usize;
                if hashes[idx] != self.prev_hashes[idx] {
                    changed_tiles += 1;
                    min_tx = min_tx.min(tx);
                    min_ty = min_ty.min(ty);
                    max_tx = max_tx.max(tx);
                    max_ty = max_ty.max(ty);
                }
            }
        }

        self.prev_hashes = hashes;
        let changed_ratio = if total_tiles > 0 {
            changed_tiles as f32 / total_tiles as f32
        } else {
            0.0
        };

        let is_unchanged = changed_ratio < threshold;
        let dirty_rect = if changed_tiles > 0 {
            let pad = self.tile_size;
            let x0 = (min_tx * self.tile_size).saturating_sub(pad);
            let y0 = (min_ty * self.tile_size).saturating_sub(pad);
            let x1 = ((max_tx + 1) * self.tile_size + pad).min(width);
            let y1 = ((max_ty + 1) * self.tile_size + pad).min(height);
            Some(Rect {
                x: x0 as i32,
                y: y0 as i32,
                width: x1 - x0,
                height: y1 - y0,
            })
        } else {
            None
        };

        DiffResult {
            changed_tiles,
            total_tiles,
            changed_ratio,
            dirty_rect,
            is_unchanged,
        }
    }
}

/// Complete high-speed, zero-data-retention frame processing pipeline:
/// Capture -> OS Privacy Shield Redact (in-place RAM) -> SIMD Resize -> Tile Diff -> Fast JPEG Encode.
pub struct FramePipeline {
    cfg: CaptureConfig,
    zeroize: bool,
    resizer: Resizer,
    differ: TileDiffer,
    shield: PrivacyShield,
    ledger: Arc<ZdrAuditLedger>,
    resize_pool: Arc<parking_lot::Mutex<Vec<Vec<u8>>>>,
}

impl FramePipeline {
    pub fn new(
        cfg: CaptureConfig,
        zeroize: bool,
        shield: PrivacyShield,
        ledger: Arc<ZdrAuditLedger>,
    ) -> Self {
        Self {
            differ: TileDiffer::new(cfg.tile_size),
            cfg,
            zeroize,
            resizer: Resizer::new(),
            shield,
            ledger,
            resize_pool: Arc::new(parking_lot::Mutex::new(Vec::with_capacity(2))),
        }
    }

    pub fn reset_diff(&mut self) {
        self.differ.reset();
    }

    /// Capture, redact, resize, diff, and encode into an ephemeral RAM-only JPEG buffer.
    pub fn capture_and_encode(
        &mut self,
        capturer: &mut dyn ScreenCapturer,
        force_full_frame: bool,
    ) -> Result<EncodedFrame> {
        let t0 = Instant::now();
        let mut raw = capturer.capture_rgba(self.zeroize, Some(self.ledger.clone()))?;
        let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.ledger.frames_captured.fetch_add(1, Ordering::Relaxed);

        let screen_w = raw.width;
        let screen_h = raw.height;

        // 1. Zero-Data-Retention Privacy Shield: mask sensitive OS windows BEFORE resize/encode.
        let t_redact = Instant::now();
        let masks = self.shield.scan_os_masks();
        let redacted_regions = self.shield.redact_rgba_in_place(
            raw.rgba.as_mut_slice(),
            screen_w,
            screen_h,
            &masks,
            Some(&self.ledger),
        );
        let redact_ms = t_redact.elapsed().as_secs_f64() * 1000.0;

        // 2. SIMD downscale to target VLM resolution (preserves aspect ratio within target box).
        let t_resize = Instant::now();
        let (dst_w, dst_h) = fit_dimensions(
            screen_w,
            screen_h,
            self.cfg.target_width,
            self.cfg.target_height,
        );

        let resized_buf = if dst_w == screen_w && dst_h == screen_h {
            raw.rgba
        } else {
            let src_img = Image::from_slice_u8(screen_w, screen_h, raw.rgba.as_mut_slice(), PixelType::U8x4)
                .context("failed to wrap source RGBA image")?;
            let mut dst_buf = EphemeralBuffer::from_pool(
                (dst_w * dst_h * 4) as usize,
                self.zeroize,
                Some(self.ledger.clone()),
                self.resize_pool.clone(),
            );
            let mut dst_img = Image::from_slice_u8(
                dst_w,
                dst_h,
                dst_buf.as_mut_slice(),
                PixelType::U8x4,
            )
            .context("failed to wrap dest RGBA image")?;
            // Bilinear with SIMD is <1ms and preserves sharp UI edges well.
            let opts = ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
            self.resizer
                .resize(&src_img, &mut dst_img, &opts)
                .context("SIMD resize failed")?;
            drop(raw.rgba); // Immediately scrub & return full-res raw buffer to pool
            dst_buf
        };
        let resize_ms = t_resize.elapsed().as_secs_f64() * 1000.0;

        // 3. Fast tile delta-diffing
        let t_diff = Instant::now();
        let diff = self.differ.diff_rgba(
            resized_buf.as_slice(),
            dst_w,
            dst_h,
            self.cfg.change_threshold,
        );
        let diff_ms = t_diff.elapsed().as_secs_f64() * 1000.0;

        // 4. Optional ROI crop if only a small region changed and full frame isn't forced
        let t_encode = Instant::now();
        let total_area = (dst_w as u64) * (dst_h as u64);
        let use_roi = !force_full_frame
            && self.cfg.enable_roi_crop
            && diff
                .dirty_rect
                .map(|r| r.area() * 100 < total_area * 35 && r.width >= 64 && r.height >= 64)
                .unwrap_or(false);

        let mut jpeg_out =
            EphemeralBuffer::with_capacity(64 * 1024, self.zeroize, Some(self.ledger.clone()));

        let (enc_w, enc_h, roi_rect) = if use_roi {
            let roi = diff.dirty_rect.unwrap();
            let cropped = crop_rgba(resized_buf.as_slice(), dst_w, roi);
            let encoder = Encoder::new(jpeg_out.vec_mut(), self.cfg.jpeg_quality);
            encoder
                .encode(&cropped, roi.width as u16, roi.height as u16, ColorType::Rgba)
                .context("JPEG ROI encode failed")?;
            // Map ROI back to full screen coordinates for model context
            let sx = screen_w as f32 / dst_w as f32;
            let sy = screen_h as f32 / dst_h as f32;
            let screen_roi = Rect {
                x: (roi.x as f32 * sx) as i32,
                y: (roi.y as f32 * sy) as i32,
                width: (roi.width as f32 * sx) as u32,
                height: (roi.height as f32 * sy) as u32,
            };
            (roi.width, roi.height, Some(screen_roi))
        } else {
            let encoder = Encoder::new(jpeg_out.vec_mut(), self.cfg.jpeg_quality);
            encoder
                .encode(
                    resized_buf.as_slice(),
                    dst_w as u16,
                    dst_h as u16,
                    ColorType::Rgba,
                )
                .context("JPEG full frame encode failed")?;
            (dst_w, dst_h, None)
        };
        drop(resized_buf); // Scrub resized RGBA immediately
        let encode_ms = t_encode.elapsed().as_secs_f64() * 1000.0;

        Ok(EncodedFrame {
            jpeg: jpeg_out,
            width: enc_w,
            height: enc_h,
            screen_width: screen_w,
            screen_height: screen_h,
            roi: roi_rect,
            changed_ratio: diff.changed_ratio,
            redacted_regions,
            capture_ms,
            redact_ms,
            resize_ms,
            diff_ms,
            encode_ms,
        })
    }

    /// Lightweight diff-only probe used for smart UI settle detection.
    pub fn probe_motion(&mut self, capturer: &mut dyn ScreenCapturer) -> Result<DiffResult> {
        let mut raw = capturer.capture_rgba(self.zeroize, Some(self.ledger.clone()))?;
        let (dst_w, dst_h) = fit_dimensions(
            raw.width,
            raw.height,
            self.cfg.target_width,
            self.cfg.target_height,
        );
        let resized = if dst_w == raw.width && dst_h == raw.height {
            raw.rgba
        } else {
            let src_img = Image::from_slice_u8(
                raw.width,
                raw.height,
                raw.rgba.as_mut_slice(),
                PixelType::U8x4,
            )?;
            let mut dst_vec = vec![0u8; (dst_w * dst_h * 4) as usize];
            let mut dst_img = Image::from_slice_u8(dst_w, dst_h, &mut dst_vec, PixelType::U8x4)?;
            let opts =
                ResizeOptions::new().resize_alg(ResizeAlg::Nearest);
            self.resizer.resize(&src_img, &mut dst_img, &opts)?;
            EphemeralBuffer::new(dst_vec, self.zeroize, Some(self.ledger.clone()))
        };
        Ok(self.differ.diff_rgba(
            resized.as_slice(),
            dst_w,
            dst_h,
            self.cfg.change_threshold,
        ))
    }
}

pub fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let scale_w = max_w as f64 / src_w as f64;
    let scale_h = max_h as f64 / src_h as f64;
    let scale = scale_w.min(scale_h);
    let w = ((src_w as f64 * scale).round() as u32).max(2) & !1;
    let h = ((src_h as f64 * scale).round() as u32).max(2) & !1;
    (w, h)
}

fn crop_rgba(src: &[u8], src_w: u32, roi: Rect) -> Vec<u8> {
    let mut out = vec![0u8; (roi.width * roi.height * 4) as usize];
    let src_stride = src_w as usize * 4;
    let dst_stride = roi.width as usize * 4;
    let x_off = roi.x as usize * 4;
    for row in 0..roi.height as usize {
        let s_idx = (roi.y as usize + row) * src_stride + x_off;
        let d_idx = row * dst_stride;
        out[d_idx..d_idx + dst_stride].copy_from_slice(&src[s_idx..s_idx + dst_stride]);
    }
    out
}

/// Deterministic synthetic screen capturer for benchmarks and automated tests.
pub struct SyntheticCapturer {
    width: u32,
    height: u32,
    frame_counter: u32,
}

impl SyntheticCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            frame_counter: 0,
        }
    }
}

impl ScreenCapturer for SyntheticCapturer {
    fn capture_rgba(
        &mut self,
        zeroize: bool,
        ledger: Option<Arc<ZdrAuditLedger>>,
    ) -> Result<RawFrame> {
        let mut rgba = vec![24u8; (self.width * self.height * 4) as usize];
        // Draw a moving UI button rectangle so tile-diffing sees realistic localized motion
        let bx = (120 + (self.frame_counter * 40) % (self.width.saturating_sub(300).max(1))) as usize;
        let by = 180usize;
        let bw = 180usize.min(self.width as usize - bx);
        let bh = 48usize.min(self.height as usize - by);
        let stride = self.width as usize * 4;
        for y in by..(by + bh) {
            for x in bx..(bx + bw) {
                let off = y * stride + x * 4;
                rgba[off] = 64;
                rgba[off + 1] = 158;
                rgba[off + 2] = 255;
                rgba[off + 3] = 255;
            }
        }
        self.frame_counter = self.frame_counter.wrapping_add(1);
        Ok(RawFrame {
            width: self.width,
            height: self.height,
            rgba: EphemeralBuffer::new(rgba, zeroize, ledger),
            captured_at: Instant::now(),
        })
    }

    fn screen_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PrivacyConfig;

    #[test]
    fn tile_differ_detects_identical_and_localized_changes() {
        let mut differ = TileDiffer::new(32);
        let mut frame = vec![30u8; 320 * 240 * 4];

        let first = differ.diff_rgba(&frame, 320, 240, 0.002);
        assert!(!first.is_unchanged);
        assert_eq!(first.changed_ratio, 1.0);

        let second = differ.diff_rgba(&frame, 320, 240, 0.002);
        assert!(second.is_unchanged);
        assert_eq!(second.changed_tiles, 0);

        // Mutate a small 20x20 patch
        for y in 40..60 {
            for x in 40..60 {
                let off = (y * 320 + x) * 4;
                frame[off] = 240;
                frame[off + 1] = 10;
                frame[off + 2] = 10;
            }
        }
        let third = differ.diff_rgba(&frame, 320, 240, 0.002);
        assert!(!third.is_unchanged);
        assert!(third.changed_ratio < 0.2);
        assert!(third.dirty_rect.is_some());
    }

    #[test]
    fn pipeline_produces_valid_jpeg_and_roi_crop() {
        let cfg = CaptureConfig::default();
        let shield = PrivacyShield::from_config(&PrivacyConfig::default());
        let ledger = ZdrAuditLedger::new();
        let mut pipe = FramePipeline::new(cfg, true, shield, ledger.clone());
        let mut cap = SyntheticCapturer::new(1920, 1080);

        let f1 = pipe.capture_and_encode(&mut cap, true).unwrap();
        assert_eq!(f1.width, 1280);
        assert_eq!(f1.height, 720);
        assert!(f1.roi.is_none());
        // Valid JPEG SOI marker FF D8
        assert_eq!(&f1.jpeg.as_slice()[0..2], &[0xFF, 0xD8]);

        let f2 = pipe.capture_and_encode(&mut cap, false).unwrap();
        assert!(f2.roi.is_some(), "small localized button move should trigger ROI crop");
        assert!(f2.jpeg.len() < f1.jpeg.len() + 4096);
    }
}
