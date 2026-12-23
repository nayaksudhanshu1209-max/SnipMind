use crate::capture::SnipImage;
use crate::config::{self, OcrConfig};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::{DynValue, Tensor};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOutput {
    pub text: String,
    pub equation_count: usize,
    pub elapsed_ms: u64,
    pub warning: Option<String>,
}

/// Spawns `snipmind.exe --ocr`, sends the cropped BGRA bytes over stdin, reads the JSON result
/// from stdout, and waits for the worker to exit so Windows immediately reclaims 100% of ONNX RAM.
pub fn run_ocr_in_subprocess(img: &SnipImage) -> Result<OcrOutput, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let cfg = config::load_or_create();
    let models_dir = config::exe_dir().join(&cfg.ocr.models_dir);
    let dll_path = resolve_ort_dll(&models_dir, &cfg.ocr.ort_dll);

    let mut cmd = Command::new(exe);
    cmd.arg("--ocr")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(dll) = dll_path {
        cmd.env("ORT_DYLIB_PATH", dll);
    }

    // Prevent console window flash on Windows
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning OCR worker: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(&img.width.to_le_bytes());
        header[4..8].copy_from_slice(&img.height.to_le_bytes());
        stdin
            .write_all(&header)
            .and_then(|_| stdin.write_all(&img.bgra))
            .map_err(|e| format!("Failed piping snip to OCR worker: {e}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("OCR worker wait failed: {e}"))?;

    if !output.stdout.is_empty() {
        if let Ok(parsed) = serde_json::from_slice::<OcrOutput>(&output.stdout) {
            return Ok(parsed);
        }
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "OCR worker failed (exit {:?}): {}",
        output.status.code(),
        stderr.trim()
    ))
}

fn resolve_ort_dll(models_dir: &Path, dll_name: &str) -> Option<PathBuf> {
    let p1 = models_dir.join(dll_name);
    if p1.exists() {
        return Some(p1);
    }
    let p2 = config::exe_dir().join(dll_name);
    if p2.exists() {
        return Some(p2);
    }
    None
}

/// Entrypoint for `--ocr` child process. Reads BGRA image from stdin, executes local ONNX OCR,
/// prints JSON `OcrOutput` to stdout, and exits immediately.
pub fn run_worker_stdio() {
    let start = Instant::now();
    let result = run_worker_inner(start);
    let out = match result {
        Ok(ok) => ok,
        Err(err) => OcrOutput {
            text: String::new(),
            equation_count: 0,
            elapsed_ms: start.elapsed().as_millis() as u64,
            warning: Some(err),
        },
    };
    if let Ok(json) = serde_json::to_vec(&out) {
        let _ = std::io::stdout().write_all(&json);
        let _ = std::io::stdout().flush();
    }
}

fn run_worker_inner(start: Instant) -> Result<OcrOutput, String> {
    let mut stdin = std::io::stdin().lock();
    let mut header = [0u8; 8];
    stdin
        .read_exact(&mut header)
        .map_err(|e| format!("Invalid OCR stdin header: {e}"))?;
    let w = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let h = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err("Invalid image dimensions received by OCR worker".into());
    }
    let mut bgra = vec![0u8; w * h * 4];
    stdin
        .read_exact(&mut bgra)
        .map_err(|e| format!("Failed reading image bytes: {e}"))?;

    let cfg = config::load_or_create();
    let models_dir = config::exe_dir().join(&cfg.ocr.models_dir);

    let mfr_enc = models_dir.join(&cfg.ocr.mfr_encoder);
    let mfr_dec = models_dir.join(&cfg.ocr.mfr_decoder);
    let mfr_tok = models_dir.join(&cfg.ocr.mfr_tokenizer);
    let det_path = models_dir.join(&cfg.ocr.text_det_model);
    let rec_path = models_dir.join(&cfg.ocr.text_rec_model);
    let dict_path = models_dir.join(&cfg.ocr.text_dict);
    let mfd_path = models_dir.join(&cfg.ocr.mfd_model);

    let has_mfr = mfr_enc.exists() && mfr_dec.exists() && mfr_tok.exists();
    let has_text = det_path.exists() && rec_path.exists() && dict_path.exists();
    let has_mfd = mfd_path.exists();

    if !has_mfr && !has_text {
        return Ok(OcrOutput {
            text: String::new(),
            equation_count: 0,
            elapsed_ms: start.elapsed().as_millis() as u64,
            warning: Some(format!(
                "No ONNX OCR models found in '{}'. See SETUP_GUIDE.txt to place Pix2Text MFR 1.5 and PP-OCR Mobile ONNX models + onnxruntime.dll.",
                models_dir.display()
            )),
        });
    }

    let threads = if cfg.ocr.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2)
    } else {
        cfg.ocr.threads
    };

    // Convert BGRA -> RGB + apply potato-friendly preprocessing (auto dark-mode invert, upscale, pad)
    let rgb = preprocess_snip(&bgra, w, h, cfg.ocr.auto_invert_dark);

    // Initialize ONNX Runtime environment once for this short-lived worker
    let env = ort::init()
        .build()
        .map_err(|e| format!("Failed initializing ONNX Runtime (ensure onnxruntime.dll is in models/): {e}"))?;

    let mut regions: Vec<LayoutBlock> = Vec::new();
    let mut equation_count = 0usize;

    // 1. Formula Detection (MFD) if model exists
    let formula_boxes = if has_mfd {
        detect_formulas_mfd(&env, &mfd_path, &rgb, threads).unwrap_or_default()
    } else {
        Vec::new()
    };

    // Smart routing:
    // - If MFD found formulas covering >70% of the snip, or only MFR is installed, run pure MFR directly.
    let total_area = (rgb.w * rgb.h).max(1) as f32;
    let formula_area: f32 = formula_boxes
        .iter()
        .map(|b| ((b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0)))
        .sum();

    if (!has_text && has_mfr) || (has_mfr && formula_boxes.len() == 1 && formula_area / total_area > 0.65) {
        let latex = run_pix2text_mfr(&env, &mfr_enc, &mfr_dec, &mfr_tok, &rgb, threads, cfg.ocr.max_tokens)?;
        let cleaned = normalize_latex(&latex);
        let formatted = if cleaned.is_empty() {
            String::new()
        } else {
            equation_count = 1;
            format!("$$\n{}\n$$", cleaned)
        };
        return Ok(OcrOutput {
            text: formatted,
            equation_count,
            elapsed_ms: start.elapsed().as_millis() as u64,
            warning: None,
        });
    }

    // 2. Run MFR lazily ONLY on detected formula crops
    if has_mfr && !formula_boxes.is_empty() {
        let mut mfr = MfrEngine::load(&env, &mfr_enc, &mfr_dec, &mfr_tok, threads)?;
        for fbox in &formula_boxes {
            let crop = rgb.crop(
                fbox.x1 as usize,
                fbox.y1 as usize,
                fbox.x2 as usize,
                fbox.y2 as usize,
            );
            let padded = crop.pad_white(12);
            if let Ok(raw_latex) = mfr.recognize(&padded, cfg.ocr.max_tokens) {
                let norm = normalize_latex(&raw_latex);
                if !norm.is_empty() {
                    equation_count += 1;
                    let text = if fbox.is_block {
                        format!("$$\n{}\n$$", norm)
                    } else {
                        format!("${}$", norm)
                    };
                    regions.push(LayoutBlock {
                        x1: fbox.x1,
                        y1: fbox.y1,
                        x2: fbox.x2,
                        y2: fbox.y2,
                        text,
                        is_block_math: fbox.is_block,
                    });
                }
            }
        }
    }

    // 3. Mask out formula regions with white, then run PP-OCR Mobile for text/code/tables
    if has_text {
        let mut masked = rgb.clone();
        for fbox in &formula_boxes {
            masked.fill_white_rect(
                fbox.x1 as usize,
                fbox.y1 as usize,
                fbox.x2 as usize,
                fbox.y2 as usize,
            );
        }
        let text_blocks = run_ppocr_mobile(&env, &det_path, &rec_path, &dict_path, &masked, threads)?;
        regions.extend(text_blocks);
    }

    // Fallback: if MFD wasn't installed and text OCR yielded very noisy math-looking output,
    // or empty output while MFR is installed, run MFR on the entire snip.
    if regions.is_empty() && has_mfr {
        let latex = run_pix2text_mfr(&env, &mfr_enc, &mfr_dec, &mfr_tok, &rgb, threads, cfg.ocr.max_tokens)?;
        let norm = normalize_latex(&latex);
        if !norm.is_empty() {
            equation_count = 1;
            regions.push(LayoutBlock {
                x1: 0.0,
                y1: 0.0,
                x2: rgb.w as f32,
                y2: rgb.h as f32,
                text: format!("$$\n{}\n$$", norm),
                is_block_math: true,
            });
        }
    }

    let merged = merge_reading_order(regions);
    Ok(OcrOutput {
        text: merged,
        equation_count,
        elapsed_ms: start.elapsed().as_millis() as u64,
        warning: None,
    })
}

// ============================================================================
// Pure-Rust Lightweight Image Preprocessing (Zero external image crates)
// ============================================================================

#[derive(Clone)]
struct RgbImage {
    w: usize,
    h: usize,
    /// Packed RGB888
    data: Vec<u8>,
}

impl RgbImage {
    fn from_bgra(bgra: &[u8], w: usize, h: usize) -> Self {
        let mut data = Vec::with_capacity(w * h * 3);
        for px in bgra.chunks_exact(4) {
            data.push(px[2]); // R
            data.push(px[1]); // G
            data.push(px[0]); // B
        }
        Self { w, h, data }
    }

    fn avg_border_luminance(&self) -> f32 {
        let mut sum = 0.0f64;
        let mut count = 0usize;
        for x in 0..self.w {
            for &y in &[0usize, self.h.saturating_sub(1)] {
                let i = (y * self.w + x) * 3;
                sum += 0.299 * self.data[i] as f64
                    + 0.587 * self.data[i + 1] as f64
                    + 0.114 * self.data[i + 2] as f64;
                count += 1;
            }
        }
        for y in 0..self.h {
            for &x in &[0usize, self.w.saturating_sub(1)] {
                let i = (y * self.w + x) * 3;
                sum += 0.299 * self.data[i] as f64
                    + 0.587 * self.data[i + 1] as f64
                    + 0.114 * self.data[i + 2] as f64;
                count += 1;
            }
        }
        if count == 0 {
            255.0
        } else {
            (sum / count as f64) as f32
        }
    }

    fn invert_in_place(&mut self) {
        for b in &mut self.data {
            *b = 255 - *b;
        }
    }

    fn resize_bilinear(&self, dst_w: usize, dst_h: usize) -> Self {
        let mut out = vec![255u8; dst_w * dst_h * 3];
        let scale_x = self.w as f32 / dst_w.max(1) as f32;
        let scale_y = self.h as f32 / dst_h.max(1) as f32;

        for y in 0..dst_h {
            let sy = (y as f32 + 0.5) * scale_y - 0.5;
            let y0 = (sy.floor() as isize).clamp(0, (self.h - 1) as isize) as usize;
            let y1 = (y0 + 1).min(self.h - 1);
            let fy = (sy - y0 as f32).clamp(0.0, 1.0);

            for x in 0..dst_w {
                let sx = (x as f32 + 0.5) * scale_x - 0.5;
                let x0 = (sx.floor() as isize).clamp(0, (self.w - 1) as isize) as usize;
                let x1 = (x0 + 1).min(self.w - 1);
                let fx = (sx - x0 as f32).clamp(0.0, 1.0);

                let i00 = (y0 * self.w + x0) * 3;
                let i10 = (y0 * self.w + x1) * 3;
                let i01 = (y1 * self.w + x0) * 3;
                let i11 = (y1 * self.w + x1) * 3;
                let dst = (y * dst_w + x) * 3;

                for c in 0..3 {
                    let top = self.data[i00 + c] as f32 * (1.0 - fx)
                        + self.data[i10 + c] as f32 * fx;
                    let bot = self.data[i01 + c] as f32 * (1.0 - fx)
                        + self.data[i11 + c] as f32 * fx;
                    out[dst + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Self {
            w: dst_w,
            h: dst_h,
            data: out,
        }
    }

    fn pad_white(&self, pad: usize) -> Self {
        let nw = self.w + pad * 2;
        let nh = self.h + pad * 2;
        let mut out = vec![255u8; nw * nh * 3];
        for y in 0..self.h {
            let src = y * self.w * 3;
            let dst = ((y + pad) * nw + pad) * 3;
            out[dst..dst + self.w * 3].copy_from_slice(&self.data[src..src + self.w * 3]);
        }
        Self {
            w: nw,
            h: nh,
            data: out,
        }
    }

    fn crop(&self, x1: usize, y1: usize, x2: usize, y2: usize) -> Self {
        let lx = x1.min(self.w.saturating_sub(1));
        let ly = y1.min(self.h.saturating_sub(1));
        let rx = x2.clamp(lx + 1, self.w);
        let ry = y2.clamp(ly + 1, self.h);
        let cw = rx - lx;
        let ch = ry - ly;
        let mut out = vec![255u8; cw * ch * 3];
        for y in 0..ch {
            let src = ((ly + y) * self.w + lx) * 3;
            let dst = y * cw * 3;
            out[dst..dst + cw * 3].copy_from_slice(&self.data[src..src + cw * 3]);
        }
        Self {
            w: cw,
            h: ch,
            data: out,
        }
    }

    fn fill_white_rect(&mut self, x1: usize, y1: usize, x2: usize, y2: usize) {
        let lx = x1.min(self.w);
        let ly = y1.min(self.h);
        let rx = x2.min(self.w);
        let ry = y2.min(self.h);
        for y in ly..ry {
            let row = (y * self.w + lx) * 3;
            let len = rx.saturating_sub(lx) * 3;
            self.data[row..row + len].fill(255);
        }
    }
}

fn preprocess_snip(bgra: &[u8], w: usize, h: usize, auto_invert_dark: bool) -> RgbImage {
    let mut img = RgbImage::from_bgra(bgra, w, h);

    // Invert dark-mode screenshots (IDEs, dark PDFs, dark websites) to crisp black-on-white
    if auto_invert_dark && img.avg_border_luminance() < 115.0 {
        img.invert_in_place();
    }

    // Upscale tiny single-line equations / small screen fonts so exponents & subscripts stay clear
    if img.h < 64 && img.w < 900 {
        let nw = img.w * 2;
        let nh = img.h * 2;
        img = img.resize_bilinear(nw, nh);
    }

    // Pad clean white border so edge parentheses, integrals, and minus signs never clip
    img.pad_white(16)
}

// ============================================================================
// Stage 1: Math Formula Detector (YOLO-based MFD ONNX)
// ============================================================================

#[derive(Clone, Debug)]
struct FormulaBox {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    score: f32,
    is_block: bool,
}

fn detect_formulas_mfd(
    env: &ort::environment::Environment,
    model_path: &Path,
    img: &RgbImage,
    threads: usize,
) -> Result<Vec<FormulaBox>, String> {
    let mut session = Session::builder(env)
        .map_err(|e| format!("MFD builder error: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("MFD opt error: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("MFD thread error: {e}"))?
        .commit_from_file(model_path)
        .map_err(|e| format!("MFD load error: {e}"))?;

    // Letterbox into 768x768 (standard Pix2Text MFD YOLOv8/11 input)
    let target = 768usize;
    let scale = (target as f32 / img.w as f32).min(target as f32 / img.h as f32);
    let rw = ((img.w as f32 * scale).round() as usize).clamp(1, target);
    let rh = ((img.h as f32 * scale).round() as usize).clamp(1, target);
    let resized = img.resize_bilinear(rw, rh);

    let mut tensor_data = vec![114.0f32 / 255.0; 3 * target * target];
    for y in 0..rh {
        for x in 0..rw {
            let src = (y * rw + x) * 3;
            for c in 0..3 {
                tensor_data[c * target * target + y * target + x] =
                    resized.data[src + c] as f32 / 255.0;
            }
        }
    }

    let input = Tensor::from_array(([1usize, 3, target, target], tensor_data))
        .map_err(|e| format!("MFD input tensor error: {e}"))?;
    let outputs = session
        .run(ort::inputs![input])
        .map_err(|e| format!("MFD inference error: {e}"))?;

    let (shape, data) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("MFD extract error: {e}"))?;

    // Expected YOLOv8 output shape: [1, 4 + num_classes, num_anchors] (typically [1, 6, N])
    if shape.len() != 3 || shape[1] < 5 {
        return Ok(Vec::new());
    }
    let channels = shape[1] as usize;
    let anchors = shape[2] as usize;
    let conf_thresh = 0.28f32;

    let mut candidates = Vec::new();
    for a in 0..anchors {
        let cx = data[0 * anchors + a];
        let cy = data[1 * anchors + a];
        let bw = data[2 * anchors + a];
        let bh = data[3 * anchors + a];

        let mut best_cls = 0usize;
        let mut best_score = 0.0f32;
        for c in 4..channels {
            let s = data[c * anchors + a];
            if s > best_score {
                best_score = s;
                best_cls = c - 4;
            }
        }
        if best_score < conf_thresh {
            continue;
        }
        let x1 = ((cx - bw * 0.5) / scale).clamp(0.0, img.w as f32);
        let y1 = ((cy - bh * 0.5) / scale).clamp(0.0, img.h as f32);
        let x2 = ((cx + bw * 0.5) / scale).clamp(0.0, img.w as f32);
        let y2 = ((cy + bh * 0.5) / scale).clamp(0.0, img.h as f32);
        if x2 - x1 < 6.0 || y2 - y1 < 6.0 {
            continue;
        }
        // Class 0 = embedding/inline, Class 1 = isolated/block in Pix2Text MFD
        candidates.push(FormulaBox {
            x1,
            y1,
            x2,
            y2,
            score: best_score,
            is_block: best_cls == 1,
        });
    }

    Ok(nms_boxes(candidates, 0.45))
}

fn iou(a: &FormulaBox, b: &FormulaBox) -> f32 {
    let ix1 = a.x1.max(b.x1);
    let iy1 = a.y1.max(b.y1);
    let ix2 = a.x2.min(b.x2);
    let iy2 = a.y2.min(b.y2);
    let inter = (ix2 - ix1).max(0.0) * (iy2 - iy1).max(0.0);
    let area_a = (a.x2 - a.x1).max(0.0) * (a.y2 - a.y1).max(0.0);
    let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
    let denom = area_a + area_b - inter;
    if denom <= 0.0 {
        0.0
    } else {
        inter / denom
    }
}

fn nms_boxes(mut boxes: Vec<FormulaBox>, iou_thresh: f32) -> Vec<FormulaBox> {
    boxes.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept = Vec::new();
    for b in boxes {
        if kept.iter().all(|k| iou(k, &b) < iou_thresh) {
            kept.push(b);
        }
    }
    kept
}

// ============================================================================
// Stage 2: PP-OCRv4 / PP-OCRv5 Mobile ONNX (DBNet Text Det + CTC Text Rec)
// ============================================================================

#[derive(Clone, Debug)]
struct LayoutBlock {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    text: String,
    is_block_math: bool,
}

fn run_ppocr_mobile(
    env: &ort::environment::Environment,
    det_path: &Path,
    rec_path: &Path,
    dict_path: &Path,
    img: &RgbImage,
    threads: usize,
) -> Result<Vec<LayoutBlock>, String> {
    let dict = load_ppocr_dict(dict_path)?;
    let mut det_sess = Session::builder(env)
        .map_err(|e| format!("PP-OCR det builder error: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("PP-OCR det opt error: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("PP-OCR det thread error: {e}"))?
        .commit_from_file(det_path)
        .map_err(|e| format!("PP-OCR det load error: {e}"))?;

    // Resize to multiples of 32 (max side 960)
    let max_side = 960.0f32;
    let ratio = if img.w.max(img.h) as f32 > max_side {
        max_side / img.w.max(img.h) as f32
    } else {
        1.0
    };
    let rw = (((img.w as f32 * ratio) / 32.0).round() as usize * 32).max(32);
    let rh = (((img.h as f32 * ratio) / 32.0).round() as usize * 32).max(32);
    let resized = img.resize_bilinear(rw, rh);

    // ImageNet normalization
    let mean = [0.485f32, 0.456, 0.406];
    let std = [0.229f32, 0.224, 0.225];
    let mut det_in = vec![0.0f32; 3 * rh * rw];
    for y in 0..rh {
        for x in 0..rw {
            let src = (y * rw + x) * 3;
            for c in 0..3 {
                let v = resized.data[src + c] as f32 / 255.0;
                det_in[c * rh * rw + y * rw + x] = (v - mean[c]) / std[c];
            }
        }
    }

    let input = Tensor::from_array(([1usize, 3, rh, rw], det_in))
        .map_err(|e| format!("PP-OCR det tensor error: {e}"))?;
    let det_out = det_sess
        .run(ort::inputs![input])
        .map_err(|e| format!("PP-OCR det run error: {e}"))?;
    let (shape, prob_map) = det_out[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("PP-OCR det extract error: {e}"))?;

    let mh = shape[shape.len() - 2] as usize;
    let mw = shape[shape.len() - 1] as usize;
    let boxes = extract_dbnet_boxes(prob_map, mw, mh, img.w, img.h);
    drop(det_out);
    drop(det_sess); // Free det memory before loading rec session

    if boxes.is_empty() {
        return Ok(Vec::new());
    }

    let mut rec_sess = Session::builder(env)
        .map_err(|e| format!("PP-OCR rec builder error: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("PP-OCR rec opt error: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("PP-OCR rec thread error: {e}"))?
        .commit_from_file(rec_path)
        .map_err(|e| format!("PP-OCR rec load error: {e}"))?;

    let mut results = Vec::new();
    let rec_h = 48usize;

    for (x1, y1, x2, y2) in boxes {
        let crop = img.crop(x1, y1, x2, y2);
        let aspect = crop.w as f32 / crop.h.max(1) as f32;
        let rec_w = ((rec_h as f32 * aspect).ceil() as usize).clamp(32, 1024);
        let line = crop.resize_bilinear(rec_w, rec_h);

        let mut rec_in = vec![0.0f32; 3 * rec_h * rec_w];
        for y in 0..rec_h {
            for x in 0..rec_w {
                let src = (y * rec_w + x) * 3;
                for c in 0..3 {
                    let v = line.data[src + c] as f32 / 255.0;
                    rec_in[c * rec_h * rec_w + y * rec_w + x] = (v - 0.5) / 0.5;
                }
            }
        }

        let tensor = Tensor::from_array(([1usize, 3, rec_h, rec_w], rec_in))
            .map_err(|e| format!("PP-OCR rec tensor error: {e}"))?;
        let out = rec_sess
            .run(ort::inputs![tensor])
            .map_err(|e| format!("PP-OCR rec run error: {e}"))?;
        let (rshape, logits) = out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("PP-OCR rec extract error: {e}"))?;

        if rshape.len() == 3 {
            let steps = rshape[1] as usize;
            let vocab = rshape[2] as usize;
            let text = ctc_greedy_decode(logits, steps, vocab, &dict);
            if !text.trim().is_empty() {
                results.push(LayoutBlock {
                    x1: x1 as f32,
                    y1: y1 as f32,
                    x2: x2 as f32,
                    y2: y2 as f32,
                    text,
                    is_block_math: false,
                });
            }
        }
    }

    Ok(results)
}

fn load_ppocr_dict(path: &Path) -> Result<Vec<String>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("Failed reading text dict: {e}"))?;
    let mut chars = vec![String::new()]; // index 0 = CTC blank
    for line in raw.lines() {
        chars.push(line.to_string());
    }
    chars.push(" ".to_string());
    Ok(chars)
}

fn ctc_greedy_decode(logits: &[f32], steps: usize, vocab: usize, dict: &[String]) -> String {
    let mut out = String::new();
    let mut prev_idx = 0usize;
    for t in 0..steps {
        let row = &logits[t * vocab..(t + 1) * vocab];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != prev_idx {
            if let Some(ch) = dict.get(best_i) {
                out.push_str(ch);
            }
        }
        prev_idx = best_i;
    }
    out
}

/// Connected-component box extraction from DBNet text probability map with unclipping margin.
fn extract_dbnet_boxes(
    prob: &[f32],
    mw: usize,
    mh: usize,
    orig_w: usize,
    orig_h: usize,
) -> Vec<(usize, usize, usize, usize)> {
    let thresh = 0.30f32;
    let mut visited = vec![false; mw * mh];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();

    let sx = orig_w as f32 / mw.max(1) as f32;
    let sy = orig_h as f32 / mh.max(1) as f32;

    for y in 0..mh {
        for x in 0..mw {
            let idx = y * mw + x;
            if visited[idx] || prob[idx] < thresh {
                continue;
            }
            visited[idx] = true;
            stack.push((x, y));

            let (mut min_x, mut max_x, mut min_y, mut max_y) = (x, x, y, y);
            let mut count = 0usize;
            while let Some((cx, cy)) = stack.pop() {
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for (dx, dy) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
                    let nx = cx as isize + dx;
                    let ny = cy as isize + dy;
                    if nx >= 0 && ny >= 0 && (nx as usize) < mw && (ny as usize) < mh {
                        let ni = (ny as usize) * mw + (nx as usize);
                        if !visited[ni] && prob[ni] >= thresh {
                            visited[ni] = true;
                            stack.push((nx as usize, ny as usize));
                        }
                    }
                }
            }

            if count < 12 {
                continue;
            }
            // DBNet shrinks boxes inward; expand slightly to restore full glyph bounds
            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            let pad_x = (bh * 0.35).max(3.0);
            let pad_y = (bh * 0.35).max(3.0);

            let x1 = (((min_x as f32 - pad_x).max(0.0)) * sx) as usize;
            let y1 = (((min_y as f32 - pad_y).max(0.0)) * sy) as usize;
            let x2 = ((((max_x as f32 + pad_x) * sx).ceil()) as usize).min(orig_w);
            let y2 = ((((max_y as f32 + pad_y) * sy).ceil()) as usize).min(orig_h);

            if x2 > x1 + 4 && y2 > y1 + 4 {
                boxes.push((x1, y1, x2, y2));
            }
        }
    }
    boxes
}

// ============================================================================
// Stage 3: Pix2Text MFR 1.5 Math-to-LaTeX (KV-Cached & Standard ONNX)
// ============================================================================

struct MfrEngine {
    encoder: Session,
    decoder: Session,
    tokenizer: HfTokenizerLite,
    bos_id: i64,
    eos_id: i64,
    uses_kv_cache: bool,
    kv_layers: usize,
    kv_heads: usize,
    kv_head_dim: usize,
}

fn run_pix2text_mfr(
    env: &ort::environment::Environment,
    enc_path: &Path,
    dec_path: &Path,
    tok_path: &Path,
    img: &RgbImage,
    threads: usize,
    max_tokens: usize,
) -> Result<String, String> {
    let mut mfr = MfrEngine::load(env, enc_path, dec_path, tok_path, threads)?;
    mfr.recognize(img, max_tokens)
}

impl MfrEngine {
    fn load(
        env: &ort::environment::Environment,
        enc_path: &Path,
        dec_path: &Path,
        tok_path: &Path,
        threads: usize,
    ) -> Result<Self, String> {
        let tokenizer = HfTokenizerLite::from_file(tok_path)?;
        let (bos_id, eos_id) = read_generation_ids(enc_path.parent());

        let encoder = Session::builder(env)
            .map_err(|e| format!("MFR encoder builder: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("MFR encoder opt: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("MFR encoder threads: {e}"))?
            .commit_from_file(enc_path)
            .map_err(|e| format!("MFR encoder load failed: {e}"))?;

        let decoder = Session::builder(env)
            .map_err(|e| format!("MFR decoder builder: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("MFR decoder opt: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("MFR decoder threads: {e}"))?
            .commit_from_file(dec_path)
            .map_err(|e| format!("MFR decoder load failed: {e}"))?;

        // Detect merged KV-cache decoder (strangelab/pix2text-mfr-1.5-onnx-cache)
        let input_names: Vec<String> = decoder
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let uses_kv_cache = input_names.iter().any(|n| n == "use_cache_branch");
        let kv_layers = input_names
            .iter()
            .filter(|n| n.ends_with(".decoder.key"))
            .count();

        // Standard TrOCR / Pix2Text MFR 1.5 decoder geometry (8 heads x 32 dim = 256 hidden, or 64 dim = 512)
        let (kv_heads, kv_head_dim) = read_decoder_kv_dims(enc_path.parent()).unwrap_or((8, 32));

        Ok(Self {
            encoder,
            decoder,
            tokenizer,
            bos_id,
            eos_id,
            uses_kv_cache,
            kv_layers: kv_layers.max(6),
            kv_heads,
            kv_head_dim,
        })
    }

    fn recognize(&mut self, img: &RgbImage, max_tokens: usize) -> Result<String, String> {
        // Resize to 384x384 preserving aspect ratio onto white canvas, normalized to [-1, 1]
        let size = 384usize;
        let scale = (size as f32 / img.w.max(1) as f32).min(size as f32 / img.h.max(1) as f32);
        let rw = ((img.w as f32 * scale).round() as usize).clamp(1, size);
        let rh = ((img.h as f32 * scale).round() as usize).clamp(1, size);
        let resized = img.resize_bilinear(rw, rh);
        let ox = (size - rw) / 2;
        let oy = (size - rh) / 2;

        let mut pixel_values = vec![1.0f32; 3 * size * size]; // white -> +1.0
        for y in 0..rh {
            for x in 0..rw {
                let src = (y * rw + x) * 3;
                for c in 0..3 {
                    let norm = (resized.data[src + c] as f32 / 255.0 - 0.5) / 0.5;
                    pixel_values[c * size * size + (oy + y) * size + (ox + x)] = norm;
                }
            }
        }

        let enc_in = Tensor::from_array(([1usize, 3, size, size], pixel_values))
            .map_err(|e| format!("MFR pixel_values tensor: {e}"))?;
        let enc_out = self
            .encoder
            .run(ort::inputs!["pixel_values" => enc_in])
            .map_err(|e| format!("MFR encoder run failed: {e}"))?;

        let (enc_shape, enc_slice) = enc_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("MFR encoder extract: {e}"))?;
        let enc_dims: Vec<usize> = enc_shape.iter().map(|&d| d as usize).collect();
        let enc_hidden = enc_slice.to_vec();
        drop(enc_out);

        let token_ids = if self.uses_kv_cache {
            self.decode_with_kv_cache(&enc_dims, &enc_hidden, max_tokens)?
        } else {
            self.decode_uncached(&enc_dims, &enc_hidden, max_tokens)?
        };

        Ok(self.tokenizer.decode(&token_ids))
    }

    /// Fast KV-cached decoding for `decoder_model_merged.onnx` (strangelab/pix2text-mfr-1.5-onnx-cache).
    fn decode_with_kv_cache(
        &mut self,
        enc_dims: &[usize],
        enc_hidden: &[f32],
        max_tokens: usize,
    ) -> Result<Vec<i64>, String> {
        let mut generated = vec![self.bos_id];
        let mut past_dec_k: Vec<(Vec<usize>, Vec<f32>)> = (0..self.kv_layers)
            .map(|_| (vec![1, self.kv_heads, 0, self.kv_head_dim], Vec::new()))
            .collect();
        let mut past_dec_v = past_dec_k.clone();
        let mut past_enc_k = past_dec_k.clone();
        let mut past_enc_v = past_dec_k.clone();

        for step in 0..max_tokens {
            let use_cache = step > 0;
            let step_ids = if use_cache {
                vec![*generated.last().unwrap()]
            } else {
                generated.clone()
            };

            let mut named_inputs: Vec<(String, DynValue)> = Vec::new();
            named_inputs.push((
                "input_ids".to_string(),
                Tensor::from_array(([1usize, step_ids.len()], step_ids))
                    .map_err(|e| format!("input_ids: {e}"))?
                    .into_dyn(),
            ));
            named_inputs.push((
                "encoder_hidden_states".to_string(),
                Tensor::from_array((enc_dims.to_vec(), enc_hidden.to_vec()))
                    .map_err(|e| format!("encoder_hidden_states: {e}"))?
                    .into_dyn(),
            ));
            named_inputs.push((
                "use_cache_branch".to_string(),
                Tensor::from_array(([1usize], vec![use_cache]))
                    .map_err(|e| format!("use_cache_branch: {e}"))?
                    .into_dyn(),
            ));

            for l in 0..self.kv_layers {
                named_inputs.push((
                    format!("past_key_values.{l}.decoder.key"),
                    Tensor::from_array((past_dec_k[l].0.clone(), past_dec_k[l].1.clone()))
                        .map_err(|e| format!("kv dec k: {e}"))?
                        .into_dyn(),
                ));
                named_inputs.push((
                    format!("past_key_values.{l}.decoder.value"),
                    Tensor::from_array((past_dec_v[l].0.clone(), past_dec_v[l].1.clone()))
                        .map_err(|e| format!("kv dec v: {e}"))?
                        .into_dyn(),
                ));
                named_inputs.push((
                    format!("past_key_values.{l}.encoder.key"),
                    Tensor::from_array((past_enc_k[l].0.clone(), past_enc_k[l].1.clone()))
                        .map_err(|e| format!("kv enc k: {e}"))?
                        .into_dyn(),
                ));
                named_inputs.push((
                    format!("past_key_values.{l}.encoder.value"),
                    Tensor::from_array((past_enc_v[l].0.clone(), past_enc_v[l].1.clone()))
                        .map_err(|e| format!("kv enc v: {e}"))?
                        .into_dyn(),
                ));
            }

            let outputs = self
                .decoder
                .run(named_inputs)
                .map_err(|e| format!("MFR cached decoder step {step}: {e}"))?;

            let next_id = argmax_last_logit(&outputs[0])?;
            if next_id == self.eos_id {
                break;
            }
            generated.push(next_id);

            // Update KV cache tensors from present.* outputs
            for l in 0..self.kv_layers {
                if let Some(val) = outputs.get(format!("present.{l}.decoder.key")) {
                    let (s, d) = val.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
                    past_dec_k[l] = (s.iter().map(|&x| x as usize).collect(), d.to_vec());
                }
                if let Some(val) = outputs.get(format!("present.{l}.decoder.value")) {
                    let (s, d) = val.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
                    past_dec_v[l] = (s.iter().map(|&x| x as usize).collect(), d.to_vec());
                }
                if !use_cache {
                    if let Some(val) = outputs.get(format!("present.{l}.encoder.key")) {
                        let (s, d) = val.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
                        past_enc_k[l] = (s.iter().map(|&x| x as usize).collect(), d.to_vec());
                    }
                    if let Some(val) = outputs.get(format!("present.{l}.encoder.value")) {
                        let (s, d) = val.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
                        past_enc_v[l] = (s.iter().map(|&x| x as usize).collect(), d.to_vec());
                    }
                }
            }
        }

        Ok(generated)
    }

    /// Standard autoregressive decoding for stock `decoder_model.onnx` (breezedeus/pix2text-mfr-1.5).
    fn decode_uncached(
        &mut self,
        enc_dims: &[usize],
        enc_hidden: &[f32],
        max_tokens: usize,
    ) -> Result<Vec<i64>, String> {
        let mut generated = vec![self.bos_id];
        for step in 0..max_tokens {
            let ids = Tensor::from_array(([1usize, generated.len()], generated.clone()))
                .map_err(|e| format!("input_ids: {e}"))?;
            let enc = Tensor::from_array((enc_dims.to_vec(), enc_hidden.to_vec()))
                .map_err(|e| format!("enc_hidden: {e}"))?;
            let outputs = self
                .decoder
                .run(ort::inputs![
                    "input_ids" => ids,
                    "encoder_hidden_states" => enc
                ])
                .map_err(|e| format!("MFR decoder step {step}: {e}"))?;
            let next_id = argmax_last_logit(&outputs[0])?;
            if next_id == self.eos_id {
                break;
            }
            generated.push(next_id);
        }
        Ok(generated)
    }
}

fn argmax_last_logit(val: &DynValue) -> Result<i64, String> {
    let (shape, logits) = val
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("logits extract: {e}"))?;
    let seq_len = shape[1] as usize;
    let vocab = shape[2] as usize;
    let offset = (seq_len - 1) * vocab;
    let slice = &logits[offset..offset + vocab];
    let mut best_i = 0usize;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &v) in slice.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best_i = i;
        }
    }
    Ok(best_i as i64)
}

fn read_generation_ids(dir: Option<&Path>) -> (i64, i64) {
    let Some(dir) = dir else {
        return (2, 2);
    };
    for name in ["generation_config.json", "config.json"] {
        if let Ok(raw) = fs::read_to_string(dir.join(name)) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                let bos = val
                    .get("decoder_start_token_id")
                    .or_else(|| val.get("bos_token_id"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(2);
                let eos = val
                    .get("eos_token_id")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(2);
                return (bos, eos);
            }
        }
    }
    (2, 2)
}

fn read_decoder_kv_dims(dir: Option<&Path>) -> Option<(usize, usize)> {
    let raw = fs::read_to_string(dir?.join("config.json")).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let dec = val.get("decoder")?;
    let d_model = dec.get("d_model")?.as_u64()? as usize;
    let heads = dec.get("decoder_attention_heads")?.as_u64()? as usize;
    if heads > 0 && d_model >= heads {
        Some((heads, d_model / heads))
    } else {
        None
    }
}

/// Zero-dependency pure-Rust decoder for HuggingFace `tokenizer.json` (BPE / ByteLevel / WordPiece).
struct HfTokenizerLite {
    id_to_token: HashMap<i64, String>,
    special_ids: Vec<i64>,
}

impl HfTokenizerLite {
    fn from_file(path: &Path) -> Result<Self, String> {
        let raw =
            fs::read_to_string(path).map_err(|e| format!("Failed reading tokenizer.json: {e}"))?;
        let val: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid tokenizer.json: {e}"))?;

        let mut id_to_token = HashMap::new();
        let mut special_ids = Vec::new();

        if let Some(vocab) = val.pointer("/model/vocab").and_then(|v| v.as_object()) {
            for (tok, id_val) in vocab {
                if let Some(id) = id_val.as_i64() {
                    id_to_token.insert(id, tok.clone());
                }
            }
        }
        if let Some(added) = val.get("added_tokens").and_then(|v| v.as_array()) {
            for item in added {
                if let (Some(id), Some(content)) = (
                    item.get("id").and_then(|v| v.as_i64()),
                    item.get("content").and_then(|v| v.as_str()),
                ) {
                    id_to_token.insert(id, content.to_string());
                    if item
                        .get("special")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        special_ids.push(id);
                    }
                }
            }
        }

        Ok(Self {
            id_to_token,
            special_ids,
        })
    }

    fn decode(&self, ids: &[i64]) -> String {
        let mut out = String::new();
        for &id in ids {
            if self.special_ids.contains(&id) {
                continue;
            }
            if let Some(piece) = self.id_to_token.get(&id) {
                if piece == "<s>" || piece == "</s>" || piece == "<pad>" {
                    continue;
                }
                // Handle GPT-2 / RoBERTa ByteLevel BPE 'Ġ' (U+0120) and SentencePiece '▁' (U+2581)
                let cleaned = piece
                    .replace('\u{0120}', " ")
                    .replace('\u{2581}', " ")
                    .replace('\u{010A}', "\n");
                out.push_str(&cleaned);
            }
        }
        out.trim().to_string()
    }
}

/// Cleans Pix2Text LaTeX token spacing artifacts (e.g., `\frac { 1 } { 2 }` -> `\frac{1}{2}`).
fn normalize_latex(s: &str) -> String {
    let mut out = s.trim().to_string();
    for (from, to) in [
        (" { ", "{"),
        (" }", "}"),
        ("{ ", "{"),
        (" }", "}"),
        (" ^ ", "^"),
        (" _ ", "_"),
        ("\\left (", "\\left("),
        ("\\right )", "\\right)"),
        ("\\left [", "\\left["),
        ("\\right ]", "\\right]"),
    ] {
        out = out.replace(from, to);
    }
    out
}

/// Sorts mixed text and math blocks into natural top-to-bottom, left-to-right reading lines.
fn merge_reading_order(mut blocks: Vec<LayoutBlock>) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    blocks.sort_by(|a, b| a.y1.total_cmp(&b.y1));

    let mut lines: Vec<Vec<LayoutBlock>> = Vec::new();
    for blk in blocks {
        let cy = (blk.y1 + blk.y2) * 0.5;
        let bh = (blk.y2 - blk.y1).max(12.0);
        if let Some(last_line) = lines.last_mut() {
            let ref_blk = &last_line[0];
            let ref_cy = (ref_blk.y1 + ref_blk.y2) * 0.5;
            let ref_h = (ref_blk.y2 - ref_blk.y1).max(12.0);
            if !blk.is_block_math
                && !ref_blk.is_block_math
                && (cy - ref_cy).abs() < ref_h.max(bh) * 0.55
            {
                last_line.push(blk);
                continue;
            }
        }
        lines.push(vec![blk]);
    }

    let mut out_lines = Vec::new();
    for mut line in lines {
        line.sort_by(|a, b| a.x1.total_cmp(&b.x1));
        let joined = line
            .into_iter()
            .map(|b| b.text)
            .collect::<Vec<_>>()
            .join(" ");
        out_lines.push(joined);
    }
    out_lines.join("\n")
}
