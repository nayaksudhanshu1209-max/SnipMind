use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Use custom assets/icon.ico if the user provides one; otherwise generate a crisp
    // multi-resolution (16, 32, 48, 256 px) native SnipMind icon automatically at build time.
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let custom_ico = manifest_dir.join("assets").join("icon.ico");
    let ico_path = if custom_ico.exists() {
        custom_ico
    } else {
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let generated = out_dir.join("snipmind.ico");
        generate_app_ico(&generated).expect("Failed generating SnipMind .ico");
        generated
    };

    let mut res = winresource::WindowsResource::new();
    // Resource ID "1" is used by Windows Explorer, Taskbar, Tray (src/main.rs), and Windows (src/ui.rs)
    res.set_icon_with_id(ico_path.to_str().unwrap(), "1");
    res.set_manifest_file("app.manifest");
    res.set("ProductName", "SnipMind");
    res.set("FileDescription", "SnipMind Local Math OCR & AI Assistant");
    res.compile().expect("Failed compiling Windows resources");
}

/// Writes a valid multi-size 32-bit BGRA Windows .ico file (16, 32, 48, 256 px) with zero external crates.
fn generate_app_ico(path: &Path) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 32, 48, 256];
    let mut dibs: Vec<Vec<u8>> = Vec::with_capacity(sizes.len());

    for &sz in sizes {
        dibs.push(render_icon_dib(sz));
    }

    let mut out = Vec::new();
    // ICONDIR header (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    let mut offset = (6 + sizes.len() * 16) as u32;
    for (i, &sz) in sizes.iter().enumerate() {
        let dim = if sz >= 256 { 0u8 } else { sz as u8 };
        let len = dibs[i].len() as u32;
        out.push(dim); // bWidth
        out.push(dim); // bHeight
        out.push(0); // bColorCount
        out.push(0); // bReserved
        out.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        out.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        out.extend_from_slice(&len.to_le_bytes()); // dwBytesInRes
        out.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += len;
    }

    for dib in dibs {
        out.extend_from_slice(&dib);
    }

    fs::write(path, out)
}

/// Renders the SnipMind icon into a Windows ICO 32-bit BGRA DIB (XOR + 1-bit AND mask).
fn render_icon_dib(size: u32) -> Vec<u8> {
    let s = size as usize;
    let xor_len = s * s * 4;
    let and_stride = ((s + 31) / 32) * 4;
    let and_len = and_stride * s;

    let mut buf = Vec::with_capacity(40 + xor_len + and_len);

    // BITMAPINFOHEADER (40 bytes) — biHeight MUST be 2 * size for ICO DIBs
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(size as i32).to_le_bytes());
    buf.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // planes
    buf.extend_from_slice(&32u16.to_le_bytes()); // bpp
    buf.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    buf.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    buf.extend_from_slice(&[0u8; 16]);

    // 4x4 supersampling for clean anti-aliased edges even at 16x16 and 32x32
    let mut rgba = vec![[0u8; 4]; s * s];
    let aa = 4usize;
    let inv = 1.0 / (s as f32);
    let sub_step = 1.0 / (aa as f32);

    for py in 0..s {
        for px in 0..s {
            let mut acc = [0.0f32; 4];
            for sy in 0..aa {
                for sx in 0..aa {
                    let u = (px as f32 + (sx as f32 + 0.5) * sub_step) * inv;
                    let v = (py as f32 + (sy as f32 + 0.5) * sub_step) * inv;
                    let c = sample_snipmind_logo(u, v);
                    for k in 0..4 {
                        acc[k] += c[k];
                    }
                }
            }
            let norm = 1.0 / ((aa * aa) as f32);
            let idx = py * s + px;
            rgba[idx] = [
                (acc[0] * norm * 255.0).clamp(0.0, 255.0) as u8,
                (acc[1] * norm * 255.0).clamp(0.0, 255.0) as u8,
                (acc[2] * norm * 255.0).clamp(0.0, 255.0) as u8,
                (acc[3] * norm * 255.0).clamp(0.0, 255.0) as u8,
            ];
        }
    }

    // XOR mask: bottom-up BGRA
    for y in (0..s).rev() {
        for x in 0..s {
            let p = rgba[y * s + x];
            buf.push(p[2]); // B
            buf.push(p[1]); // G
            buf.push(p[0]); // R
            buf.push(p[3]); // A
        }
    }

    // AND mask: bottom-up 1bpp (1 = transparent, 0 = opaque)
    for y in (0..s).rev() {
        let mut row = vec![0u8; and_stride];
        for x in 0..s {
            if rgba[y * s + x][3] < 128 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        buf.extend_from_slice(&row);
    }

    buf
}

/// Evaluates the SnipMind vector logo at normalized coordinates (u, v) in [0, 1] x [0, 1].
/// Design: Soft-black rounded tile, subtle slate-blue rim, 4 snip viewfinder brackets, and bold Sigma glyph.
fn sample_snipmind_logo(u: f32, v: f32) -> [f32; 4] {
    let x = u * 2.0 - 1.0;
    let y = v * 2.0 - 1.0;

    // Rounded square SDF
    let half = 0.88f32;
    let rad = 0.30f32;
    let qx = x.abs() - (half - rad);
    let qy = y.abs() - (half - rad);
    let sd_tile = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
    if sd_tile > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Base dark slate gradient (#161B26 -> #1F2738)
    let grad = ((u + v) * 0.5).clamp(0.0, 1.0);
    let mut r = 0.086 + grad * 0.045;
    let mut g = 0.106 + grad * 0.055;
    let mut b = 0.149 + grad * 0.080;

    // Subtle outer border rim
    if sd_tile > -0.055 {
        r = 0.25 + grad * 0.12;
        g = 0.38 + grad * 0.16;
        b = 0.62 + grad * 0.24;
    }

    // 4 crisp snip-crop viewfinder corner brackets (slate-blue #5B8DEF)
    let ax = x.abs();
    let ay = y.abs();
    let outer = 0.62f32;
    let thick = 0.095f32;
    let arm_min = 0.26f32;
    let in_horiz_arm = ax >= arm_min && ax <= outer && ay >= (outer - thick) && ay <= outer;
    let in_vert_arm = ay >= arm_min && ay <= outer && ax >= (outer - thick) && ax <= outer;
    if in_horiz_arm || in_vert_arm {
        let t = (u * 0.6 + v * 0.4).clamp(0.0, 1.0);
        r = 0.30 + t * 0.15;
        g = 0.62 + t * 0.14;
        b = 0.98;
    }

    // Bold centered Sigma (Σ) math emblem in crisp ice-white / cyan
    let d_top = dist_segment(x, y, -0.28, -0.32, 0.28, -0.32);
    let d_bot = dist_segment(x, y, -0.28, 0.32, 0.28, 0.32);
    let d_d1 = dist_segment(x, y, -0.26, -0.30, 0.06, 0.0);
    let d_d2 = dist_segment(x, y, 0.06, 0.0, -0.26, 0.30);
    let d_serif_t = dist_segment(x, y, 0.28, -0.32, 0.28, -0.21);
    let d_serif_b = dist_segment(x, y, 0.28, 0.32, 0.28, 0.21);
    let d_sigma = d_top
        .min(d_bot)
        .min(d_d1)
        .min(d_d2)
        .min(d_serif_t)
        .min(d_serif_b);

    if d_sigma <= 0.062 {
        r = 0.95;
        g = 0.97;
        b = 1.00;
    }

    [r, g, b, 1.0]
}

fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let denom = (abx * abx + aby * aby).max(1e-6);
    let t = ((apx * abx + apy * aby) / denom).clamp(0.0, 1.0);
    (px - (ax + t * abx)).hypot(py - (ay + t * aby))
}
