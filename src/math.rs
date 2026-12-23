use windows::core::w;
use windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1HwndRenderTarget, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_NONE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_METRICS,
};

#[derive(Debug, Clone)]
pub enum MathNode {
    Row(Vec<MathNode>),
    Symbol { text: String, italic: bool },
    Frac { num: Box<MathNode>, den: Box<MathNode>, bar: bool },
    Sqrt { index: Option<Box<MathNode>>, body: Box<MathNode> },
    Scripts {
        base: Box<MathNode>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    BigOp {
        symbol: String,
        lower: Option<Box<MathNode>>,
        upper: Option<Box<MathNode>>,
    },
    Accent { mark: String, body: Box<MathNode> },
    Delimited { left: String, right: String, body: Box<MathNode> },
    Matrix {
        left: String,
        right: String,
        rows: Vec<Vec<MathNode>>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct MathBox {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
}

impl MathBox {
    pub fn height(&self) -> f32 {
        self.ascent + self.descent
    }
}

pub struct MathTypesetter<'a> {
    pub dwrite: &'a IDWriteFactory,
}

impl<'a> MathTypesetter<'a> {
    pub fn new(dwrite: &'a IDWriteFactory) -> Self {
        Self { dwrite }
    }

    fn make_format(&self, size: f32, italic: bool) -> Option<IDWriteTextFormat> {
        let style = if italic {
            DWRITE_FONT_STYLE_ITALIC
        } else {
            DWRITE_FONT_STYLE_NORMAL
        };
        unsafe {
            self.dwrite
                .CreateTextFormat(
                    w!("Cambria Math"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    style,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.max(7.0),
                    w!("en-us"),
                )
                .ok()
        }
    }

    fn measure_text(&self, text: &str, size: f32, italic: bool) -> MathBox {
        if text.is_empty() {
            return MathBox {
                width: 0.0,
                ascent: size * 0.72,
                descent: size * 0.25,
            };
        }
        let Some(fmt) = self.make_format(size, italic) else {
            return MathBox {
                width: text.chars().count() as f32 * size * 0.55,
                ascent: size * 0.75,
                descent: size * 0.25,
            };
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &fmt, 4000.0, 2000.0) {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    let h = metrics.height.max(size);
                    return MathBox {
                        width: metrics.widthIncludingTrailingWhitespace,
                        ascent: h * 0.74,
                        descent: h * 0.26,
                    };
                }
            }
        }
        MathBox {
            width: text.chars().count() as f32 * size * 0.55,
            ascent: size * 0.74,
            descent: size * 0.26,
        }
    }

    fn draw_text(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        text: &str,
        x: f32,
        baseline_y: f32,
        size: f32,
        italic: bool,
    ) {
        if text.is_empty() {
            return;
        }
        let Some(fmt) = self.make_format(size, italic) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &fmt, 4000.0, 2000.0) {
                let mut m = DWRITE_TEXT_METRICS::default();
                let _ = layout.GetMetrics(&mut m);
                let top = baseline_y - m.height.max(size) * 0.74;
                rt.DrawTextLayout(
                    D2D_POINT_2F { x, y: top },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
    }

    pub fn measure(&self, node: &MathNode, font_size: f32, display: bool) -> MathBox {
        let axis = font_size * 0.28;
        match node {
            MathNode::Symbol { text, italic } => self.measure_text(text, font_size, *italic),
            MathNode::Row(items) => {
                let mut width = 0.0f32;
                let mut ascent = font_size * 0.65;
                let mut descent = font_size * 0.25;
                for item in items {
                    let b = self.measure(item, font_size, display);
                    width += b.width + 1.0;
                    ascent = ascent.max(b.ascent);
                    descent = descent.max(b.descent);
                }
                MathBox {
                    width: (width - 1.0).max(0.0),
                    ascent,
                    descent,
                }
            }
            MathNode::Frac { num, den, .. } => {
                let sub_size = if display {
                    font_size * 0.88
                } else {
                    font_size * 0.74
                };
                let nb = self.measure(num, sub_size, false);
                let db = self.measure(den, sub_size, false);
                let pad_x = 6.0;
                let gap = 3.5;
                MathBox {
                    width: nb.width.max(db.width) + pad_x * 2.0,
                    ascent: axis + gap + nb.height(),
                    descent: (gap + db.height() - axis).max(font_size * 0.35),
                }
            }
            MathNode::Sqrt { index, body } => {
                let bb = self.measure(body, font_size, display);
                let hook_w = (font_size * 0.62).max(10.0);
                let idx_extra = if let Some(idx) = index {
                    let ib = self.measure(idx, font_size * 0.58, false);
                    (ib.width - hook_w * 0.45).max(0.0)
                } else {
                    0.0
                };
                MathBox {
                    width: idx_extra + hook_w + bb.width + 4.0,
                    ascent: bb.ascent + 5.0,
                    descent: bb.descent + 1.5,
                }
            }
            MathNode::Scripts { base, sub, sup } => {
                let bb = self.measure(base, font_size, display);
                let s_size = font_size * 0.68;
                let sub_b = sub.as_ref().map(|n| self.measure(n, s_size, false));
                let sup_b = sup.as_ref().map(|n| self.measure(n, s_size, false));
                let script_w = sub_b
                    .map(|b| b.width)
                    .unwrap_or(0.0)
                    .max(sup_b.map(|b| b.width).unwrap_or(0.0));
                let sup_shift = (bb.ascent * 0.52).max(font_size * 0.38);
                let sub_shift = (bb.descent * 0.55).max(font_size * 0.24);
                let ascent = bb
                    .ascent
                    .max(sup_b.map(|b| sup_shift + b.ascent).unwrap_or(0.0));
                let descent = bb
                    .descent
                    .max(sub_b.map(|b| sub_shift + b.descent).unwrap_or(0.0));
                MathBox {
                    width: bb.width + script_w + 2.0,
                    ascent,
                    descent,
                }
            }
            MathNode::BigOp {
                symbol,
                lower,
                upper,
            } => {
                let op_size = if display {
                    font_size * 1.55
                } else {
                    font_size * 1.15
                };
                let ob = self.measure_text(symbol, op_size, false);
                let lim_size = font_size * 0.66;
                let lb = lower.as_ref().map(|n| self.measure(n, lim_size, false));
                let ub = upper.as_ref().map(|n| self.measure(n, lim_size, false));

                if display && symbol != "∫" && symbol != "∮" {
                    // Stack limits directly above and below (\sum, \prod, \lim)
                    let w = ob
                        .width
                        .max(lb.map(|b| b.width).unwrap_or(0.0))
                        .max(ub.map(|b| b.width).unwrap_or(0.0))
                        + 6.0;
                    let ascent = ob.ascent + ub.map(|b| b.height() + 2.0).unwrap_or(0.0);
                    let descent = ob.descent + lb.map(|b| b.height() + 2.0).unwrap_or(0.0);
                    MathBox {
                        width: w,
                        ascent,
                        descent,
                    }
                } else {
                    // Side limits (integrals & inline operators)
                    let lim_w = lb
                        .map(|b| b.width)
                        .unwrap_or(0.0)
                        .max(ub.map(|b| b.width).unwrap_or(0.0));
                    let ascent = ob
                        .ascent
                        .max(ub.map(|b| ob.ascent * 0.65 + b.ascent).unwrap_or(0.0));
                    let descent = ob
                        .descent
                        .max(lb.map(|b| ob.descent * 0.65 + b.descent).unwrap_or(0.0));
                    MathBox {
                        width: ob.width + lim_w + 4.0,
                        ascent,
                        descent,
                    }
                }
            }
            MathNode::Accent { body, .. } => {
                let bb = self.measure(body, font_size, display);
                MathBox {
                    width: bb.width,
                    ascent: bb.ascent + font_size * 0.35,
                    descent: bb.descent,
                }
            }
            MathNode::Delimited { left, right, body } => {
                let bb = self.measure(body, font_size, display);
                let lw = if left.is_empty() || left == "." { 0.0 } else { 9.0 };
                let rw = if right.is_empty() || right == "." { 0.0 } else { 9.0 };
                MathBox {
                    width: lw + bb.width + rw + 4.0,
                    ascent: bb.ascent + 2.0,
                    descent: bb.descent + 2.0,
                }
            }
            MathNode::Matrix { left, right, rows } => {
                let (col_w, row_h) = self.measure_matrix_grid(rows, font_size);
                let col_gap = 12.0;
                let row_gap = 6.0;
                let grid_w: f32 = col_w.iter().sum::<f32>()
                    + col_gap * col_w.len().saturating_sub(1) as f32;
                let grid_h: f32 = row_h.iter().sum::<f32>()
                    + row_gap * row_h.len().saturating_sub(1) as f32;
                let lw = if left.is_empty() || left == "." { 0.0 } else { 11.0 };
                let rw = if right.is_empty() || right == "." { 0.0 } else { 11.0 };
                MathBox {
                    width: lw + grid_w + rw + 8.0,
                    ascent: grid_h * 0.5 + axis,
                    descent: (grid_h * 0.5 - axis).max(4.0),
                }
            }
        }
    }

    fn measure_matrix_grid(&self, rows: &[Vec<MathNode>], font_size: f32) -> (Vec<f32>, Vec<f32>) {
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let mut col_w = vec![0.0f32; cols];
        let mut row_h = vec![font_size; rows.len()];
        for (r_idx, row) in rows.iter().enumerate() {
            for (c_idx, cell) in row.iter().enumerate() {
                let b = self.measure(cell, font_size * 0.92, false);
                col_w[c_idx] = col_w[c_idx].max(b.width);
                row_h[r_idx] = row_h[r_idx].max(b.height());
            }
        }
        (col_w, row_h)
    }

    pub fn draw(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        node: &MathNode,
        x: f32,
        baseline_y: f32,
        font_size: f32,
        display: bool,
    ) {
        let axis = font_size * 0.28;
        match node {
            MathNode::Symbol { text, italic } => {
                self.draw_text(rt, brush, text, x, baseline_y, font_size, *italic);
            }
            MathNode::Row(items) => {
                let mut cx = x;
                for item in items {
                    let b = self.measure(item, font_size, display);
                    self.draw(rt, brush, item, cx, baseline_y, font_size, display);
                    cx += b.width + 1.0;
                }
            }
            MathNode::Frac { num, den, bar } => {
                let sub_size = if display {
                    font_size * 0.88
                } else {
                    font_size * 0.74
                };
                let nb = self.measure(num, sub_size, false);
                let db = self.measure(den, sub_size, false);
                let full_w = nb.width.max(db.width) + 12.0;
                let bar_y = baseline_y - axis;
                let gap = 3.5;

                // Numerator centered above bar
                let nx = x + (full_w - nb.width) * 0.5;
                let n_base = bar_y - gap - nb.descent;
                self.draw(rt, brush, num, nx, n_base, sub_size, false);

                // Horizontal fraction bar (vinculum)
                if *bar {
                    unsafe {
                        rt.DrawLine(
                            D2D_POINT_2F { x: x + 2.0, y: bar_y },
                            D2D_POINT_2F { x: x + full_w - 2.0, y: bar_y },
                            brush,
                            1.25,
                            None,
                        );
                    }
                }

                // Denominator centered below bar
                let dx = x + (full_w - db.width) * 0.5;
                let d_base = bar_y + gap + db.ascent;
                self.draw(rt, brush, den, dx, d_base, sub_size, false);
            }
            MathNode::Sqrt { index, body } => {
                let bb = self.measure(body, font_size, display);
                let hook_w = (font_size * 0.62).max(10.0);
                let idx_extra = if let Some(idx) = index {
                    let ib = self.measure(idx, font_size * 0.58, false);
                    let ix = x;
                    let iy = baseline_y - bb.ascent * 0.52;
                    self.draw(rt, brush, idx, ix, iy, font_size * 0.58, false);
                    (ib.width - hook_w * 0.45).max(0.0)
                } else {
                    0.0
                };

                let rx = x + idx_extra;
                let top_y = baseline_y - bb.ascent - 3.0;
                let bot_y = baseline_y + bb.descent;
                let mid_y = baseline_y - bb.ascent * 0.25;
                let body_x = rx + hook_w;

                unsafe {
                    // Crisp vector radical hook + diagonal + overbar
                    rt.DrawLine(
                        D2D_POINT_2F { x: rx, y: mid_y },
                        D2D_POINT_2F { x: rx + hook_w * 0.28, y: mid_y - 1.5 },
                        brush,
                        1.2,
                        None,
                    );
                    rt.DrawLine(
                        D2D_POINT_2F { x: rx + hook_w * 0.28, y: mid_y - 1.5 },
                        D2D_POINT_2F { x: rx + hook_w * 0.55, y: bot_y },
                        brush,
                        1.5,
                        None,
                    );
                    rt.DrawLine(
                        D2D_POINT_2F { x: rx + hook_w * 0.55, y: bot_y },
                        D2D_POINT_2F { x: body_x - 1.0, y: top_y },
                        brush,
                        1.3,
                        None,
                    );
                    rt.DrawLine(
                        D2D_POINT_2F { x: body_x - 1.0, y: top_y },
                        D2D_POINT_2F { x: body_x + bb.width + 3.0, y: top_y },
                        brush,
                        1.25,
                        None,
                    );
                }
                self.draw(rt, brush, body, body_x, baseline_y, font_size, display);
            }
            MathNode::Scripts { base, sub, sup } => {
                let bb = self.measure(base, font_size, display);
                self.draw(rt, brush, base, x, baseline_y, font_size, display);
                let s_size = font_size * 0.68;
                let sx = x + bb.width + 1.0;
                if let Some(sup_n) = sup {
                    let shift = (bb.ascent * 0.52).max(font_size * 0.38);
                    self.draw(rt, brush, sup_n, sx, baseline_y - shift, s_size, false);
                }
                if let Some(sub_n) = sub {
                    let shift = (bb.descent * 0.55).max(font_size * 0.24);
                    self.draw(rt, brush, sub_n, sx, baseline_y + shift, s_size, false);
                }
            }
            MathNode::BigOp {
                symbol,
                lower,
                upper,
            } => {
                let op_size = if display {
                    font_size * 1.55
                } else {
                    font_size * 1.15
                };
                let ob = self.measure_text(symbol, op_size, false);
                let lim_size = font_size * 0.66;
                let lb = lower.as_ref().map(|n| self.measure(n, lim_size, false));
                let ub = upper.as_ref().map(|n| self.measure(n, lim_size, false));

                if display && symbol != "∫" && symbol != "∮" {
                    let full_w = ob
                        .width
                        .max(lb.map(|b| b.width).unwrap_or(0.0))
                        .max(ub.map(|b| b.width).unwrap_or(0.0))
                        + 6.0;
                    let ox = x + (full_w - ob.width) * 0.5;
                    self.draw_text(rt, brush, symbol, ox, baseline_y, op_size, false);
                    if let (Some(u), Some(ubox)) = (upper, ub) {
                        let ux = x + (full_w - ubox.width) * 0.5;
                        let uy = baseline_y - ob.ascent - ubox.descent - 1.5;
                        self.draw(rt, brush, u, ux, uy, lim_size, false);
                    }
                    if let (Some(l), Some(lbox)) = (lower, lb) {
                        let lx = x + (full_w - lbox.width) * 0.5;
                        let ly = baseline_y + ob.descent + lbox.ascent + 1.5;
                        self.draw(rt, brush, l, lx, ly, lim_size, false);
                    }
                } else {
                    self.draw_text(rt, brush, symbol, x, baseline_y, op_size, false);
                    let sx = x + ob.width + 1.5;
                    if let Some(u) = upper {
                        self.draw(rt, brush, u, sx, baseline_y - ob.ascent * 0.62, lim_size, false);
                    }
                    if let Some(l) = lower {
                        self.draw(rt, brush, l, sx, baseline_y + ob.descent * 0.72, lim_size, false);
                    }
                }
            }
            MathNode::Accent { mark, body } => {
                let bb = self.measure(body, font_size, display);
                self.draw(rt, brush, body, x, baseline_y, font_size, display);
                let top_y = baseline_y - bb.ascent - 2.0;
                if mark == "bar" {
                    unsafe {
                        rt.DrawLine(
                            D2D_POINT_2F { x, y: top_y },
                            D2D_POINT_2F { x: x + bb.width, y: top_y },
                            brush,
                            1.2,
                            None,
                        );
                    }
                } else {
                    let glyph = match mark.as_str() {
                        "vec" => "→",
                        "hat" => "^",
                        "tilde" => "~",
                        "dot" => "·",
                        "ddot" => "··",
                        _ => "^",
                    };
                    let mb = self.measure_text(glyph, font_size * 0.75, false);
                    let mx = x + (bb.width - mb.width) * 0.5;
                    self.draw_text(rt, brush, glyph, mx, top_y + 3.0, font_size * 0.75, false);
                }
            }
            MathNode::Delimited { left, right, body } => {
                let bb = self.measure(body, font_size, display);
                let top_y = baseline_y - bb.ascent - 1.5;
                let bot_y = baseline_y + bb.descent + 1.5;
                let mut cx = x;
                if !left.is_empty() && left != "." {
                    draw_stretchy_delim(rt, brush, left, cx, top_y, bot_y);
                    cx += 10.0;
                }
                self.draw(rt, brush, body, cx, baseline_y, font_size, display);
                cx += bb.width + 2.0;
                if !right.is_empty() && right != "." {
                    draw_stretchy_delim(rt, brush, right, cx, top_y, bot_y);
                }
            }
            MathNode::Matrix { left, right, rows } => {
                let (col_w, row_h) = self.measure_matrix_grid(rows, font_size);
                let col_gap = 12.0;
                let row_gap = 6.0;
                let grid_w: f32 = col_w.iter().sum::<f32>()
                    + col_gap * col_w.len().saturating_sub(1) as f32;
                let grid_h: f32 = row_h.iter().sum::<f32>()
                    + row_gap * row_h.len().saturating_sub(1) as f32;

                let top_y = baseline_y - axis - grid_h * 0.5;
                let bot_y = top_y + grid_h;
                let mut cx = x;
                if !left.is_empty() && left != "." {
                    draw_stretchy_delim(rt, brush, left, cx, top_y - 2.0, bot_y + 2.0);
                    cx += 12.0;
                }

                let mut ry = top_y;
                for (r_idx, row) in rows.iter().enumerate() {
                    let mut col_x = cx;
                    let rh = row_h[r_idx];
                    for (c_idx, cell) in row.iter().enumerate() {
                        let cb = self.measure(cell, font_size * 0.92, false);
                        let cell_x = col_x + (col_w[c_idx] - cb.width) * 0.5;
                        let cell_base = ry + (rh - cb.height()) * 0.5 + cb.ascent;
                        self.draw(rt, brush, cell, cell_x, cell_base, font_size * 0.92, false);
                        col_x += col_w[c_idx] + col_gap;
                    }
                    ry += rh + row_gap;
                }

                if !right.is_empty() && right != "." {
                    draw_stretchy_delim(rt, brush, right, cx + grid_w + 2.0, top_y - 2.0, bot_y + 2.0);
                }
            }
        }
    }
}

/// Draws clean vector stretchy delimiters: `(`, `)`, `[`, `]`, `{`, `}`, `|`, `‖`.
fn draw_stretchy_delim(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    delim: &str,
    x: f32,
    top: f32,
    bot: f32,
) {
    let mid = (top + bot) * 0.5;
    let w = 7.0;
    unsafe {
        match delim {
            "[" => {
                rt.DrawLine(D2D_POINT_2F { x: x + w, y: top }, D2D_POINT_2F { x: x + 2.0, y: top }, brush, 1.4, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 2.0, y: top }, D2D_POINT_2F { x: x + 2.0, y: bot }, brush, 1.4, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 2.0, y: bot }, D2D_POINT_2F { x: x + w, y: bot }, brush, 1.4, None);
            }
            "]" => {
                rt.DrawLine(D2D_POINT_2F { x, y: top }, D2D_POINT_2F { x: x + w - 2.0, y: top }, brush, 1.4, None);
                rt.DrawLine(D2D_POINT_2F { x: x + w - 2.0, y: top }, D2D_POINT_2F { x: x + w - 2.0, y: bot }, brush, 1.4, None);
                rt.DrawLine(D2D_POINT_2F { x: x + w - 2.0, y: bot }, D2D_POINT_2F { x, y: bot }, brush, 1.4, None);
            }
            "(" => {
                let segs = 10;
                for s in 0..segs {
                    let t0 = (s as f32 / segs as f32) * 2.0 - 1.0;
                    let t1 = ((s + 1) as f32 / segs as f32) * 2.0 - 1.0;
                    let y0 = mid + t0 * (bot - top) * 0.5;
                    let y1 = mid + t1 * (bot - top) * 0.5;
                    let x0 = x + 2.0 + t0 * t0 * 5.0;
                    let x1 = x + 2.0 + t1 * t1 * 5.0;
                    rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, brush, 1.35, None);
                }
            }
            ")" => {
                let segs = 10;
                for s in 0..segs {
                    let t0 = (s as f32 / segs as f32) * 2.0 - 1.0;
                    let t1 = ((s + 1) as f32 / segs as f32) * 2.0 - 1.0;
                    let y0 = mid + t0 * (bot - top) * 0.5;
                    let y1 = mid + t1 * (bot - top) * 0.5;
                    let x0 = x + w - 2.0 - t0 * t0 * 5.0;
                    let x1 = x + w - 2.0 - t1 * t1 * 5.0;
                    rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, brush, 1.35, None);
                }
            }
            "{" => {
                rt.DrawLine(D2D_POINT_2F { x: x + w, y: top }, D2D_POINT_2F { x: x + 4.0, y: top + 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 4.0, y: top + 3.0 }, D2D_POINT_2F { x: x + 4.0, y: mid - 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 4.0, y: mid - 3.0 }, D2D_POINT_2F { x: x + 1.0, y: mid }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 1.0, y: mid }, D2D_POINT_2F { x: x + 4.0, y: mid + 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 4.0, y: mid + 3.0 }, D2D_POINT_2F { x: x + 4.0, y: bot - 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 4.0, y: bot - 3.0 }, D2D_POINT_2F { x: x + w, y: bot }, brush, 1.35, None);
            }
            "}" => {
                rt.DrawLine(D2D_POINT_2F { x, y: top }, D2D_POINT_2F { x: x + 3.0, y: top + 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 3.0, y: top + 3.0 }, D2D_POINT_2F { x: x + 3.0, y: mid - 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 3.0, y: mid - 3.0 }, D2D_POINT_2F { x: x + 6.0, y: mid }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 6.0, y: mid }, D2D_POINT_2F { x: x + 3.0, y: mid + 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 3.0, y: mid + 3.0 }, D2D_POINT_2F { x: x + 3.0, y: bot - 3.0 }, brush, 1.35, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 3.0, y: bot - 3.0 }, D2D_POINT_2F { x, y: bot }, brush, 1.35, None);
            }
            "|" => {
                rt.DrawLine(D2D_POINT_2F { x: x + 3.5, y: top }, D2D_POINT_2F { x: x + 3.5, y: bot }, brush, 1.35, None);
            }
            "‖" => {
                rt.DrawLine(D2D_POINT_2F { x: x + 2.0, y: top }, D2D_POINT_2F { x: x + 2.0, y: bot }, brush, 1.2, None);
                rt.DrawLine(D2D_POINT_2F { x: x + 5.0, y: top }, D2D_POINT_2F { x: x + 5.0, y: bot }, brush, 1.2, None);
            }
            _ => {}
        }
    }
}

// ============================================================================
// Recursive-Descent LaTeX Math Parser
// ============================================================================

pub fn parse_latex(input: &str) -> MathNode {
    let mut p = Parser {
        chars: input.chars().collect(),
        pos: 0,
    };
    p.parse_seq(None)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\r' | '\n')) {
            self.pos += 1;
        }
    }

    fn parse_seq(&mut self, stop: Option<char>) -> MathNode {
        let mut nodes = Vec::new();
        while let Some(ch) = self.peek() {
            if Some(ch) == stop {
                self.pos += 1;
                break;
            }
            if ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n' {
                self.pos += 1;
                continue;
            }
            if ch == '&' {
                break;
            }
            if ch == '\\' && self.starts_with("\\right") && stop.is_none() {
                break;
            }
            if ch == '\\' && (self.starts_with("\\end{") || self.starts_with("\\\\")) {
                break;
            }

            let Some(atom) = self.parse_atom() else {
                break;
            };
            let with_scripts = self.attach_scripts(atom);
            nodes.push(with_scripts);
        }
        if nodes.len() == 1 {
            nodes.pop().unwrap()
        } else {
            MathNode::Row(nodes)
        }
    }

    fn starts_with(&self, s: &str) -> bool {
        let target: Vec<char> = s.chars().collect();
        if self.pos + target.len() > self.chars.len() {
            return false;
        }
        self.chars[self.pos..self.pos + target.len()] == target[..]
    }

    fn parse_arg(&mut self) -> MathNode {
        self.skip_ws();
        if self.peek() == Some('{') {
            self.pos += 1;
            self.parse_seq(Some('}'))
        } else {
            self.parse_atom()
                .unwrap_or_else(|| MathNode::Symbol {
                    text: String::new(),
                    italic: false,
                })
        }
    }

    fn parse_braced_raw(&mut self) -> String {
        self.skip_ws();
        if self.peek() != Some('{') {
            return String::new();
        }
        self.pos += 1;
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(ch) = self.next() {
            match ch {
                '{' => {
                    depth += 1;
                    out.push(ch);
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
        out
    }

    fn attach_scripts(&mut self, base: MathNode) -> MathNode {
        let mut sub: Option<Box<MathNode>> = None;
        let mut sup: Option<Box<MathNode>> = None;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('_') => {
                    self.pos += 1;
                    sub = Some(Box::new(self.parse_arg()));
                }
                Some('^') => {
                    self.pos += 1;
                    sup = Some(Box::new(self.parse_arg()));
                }
                _ => break,
            }
        }
        if sub.is_none() && sup.is_none() {
            return base;
        }
        if let MathNode::BigOp { symbol, .. } = base {
            return MathNode::BigOp {
                symbol,
                lower: sub,
                upper: sup,
            };
        }
        MathNode::Scripts {
            base: Box::new(base),
            sub,
            sup,
        }
    }

    fn parse_atom(&mut self) -> Option<MathNode> {
        self.skip_ws();
        let ch = self.peek()?;
        match ch {
            '{' => {
                self.pos += 1;
                Some(self.parse_seq(Some('}')))
            }
            '\\' => self.parse_command(),
            '+' | '-' | '=' | '<' | '>' => {
                self.pos += 1;
                let s = if ch == '-' { " − " } else { "" };
                let text = if s.is_empty() {
                    format!(" {ch} ")
                } else {
                    s.to_string()
                };
                Some(MathNode::Symbol { text, italic: false })
            }
            '0'..='9' => {
                let mut num = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || c == '.' {
                        num.push(c);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Some(MathNode::Symbol {
                    text: num,
                    italic: false,
                })
            }
            'a'..='z' | 'A'..='Z' => {
                self.pos += 1;
                Some(MathNode::Symbol {
                    text: ch.to_string(),
                    italic: true,
                })
            }
            _ => {
                self.pos += 1;
                Some(MathNode::Symbol {
                    text: ch.to_string(),
                    italic: false,
                })
            }
        }
    }

    fn read_cmd_name(&mut self) -> String {
        let mut name = String::new();
        if let Some(c) = self.peek() {
            if !c.is_ascii_alphabetic() {
                self.pos += 1;
                name.push(c);
                return name;
            }
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                name.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        name
    }

    fn read_delim(&mut self) -> String {
        self.skip_ws();
        if self.peek() == Some('\\') {
            self.pos += 1;
            let cmd = self.read_cmd_name();
            match cmd.as_str() {
                "{" => "{".into(),
                "}" => "}".into(),
                "|" | "Vert" => "‖".into(),
                "lvert" | "rvert" => "|".into(),
                _ => cmd,
            }
        } else if let Some(c) = self.next() {
            c.to_string()
        } else {
            String::new()
        }
    }

    fn parse_command(&mut self) -> Option<MathNode> {
        self.pos += 1; // consume '\'
        let cmd = self.read_cmd_name();
        match cmd.as_str() {
            "frac" | "dfrac" | "tfrac" => {
                let num = self.parse_arg();
                let den = self.parse_arg();
                Some(MathNode::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    bar: true,
                })
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_arg();
                let den = self.parse_arg();
                Some(MathNode::Delimited {
                    left: "(".into(),
                    right: ")".into(),
                    body: Box::new(MathNode::Frac {
                        num: Box::new(num),
                        den: Box::new(den),
                        bar: false,
                    }),
                })
            }
            "sqrt" => {
                self.skip_ws();
                let index = if self.peek() == Some('[') {
                    self.pos += 1;
                    Some(Box::new(self.parse_seq(Some(']'))))
                } else {
                    None
                };
                let body = self.parse_arg();
                Some(MathNode::Sqrt {
                    index,
                    body: Box::new(body),
                })
            }
            "sum" => Some(MathNode::BigOp { symbol: "∑".into(), lower: None, upper: None }),
            "prod" => Some(MathNode::BigOp { symbol: "∏".into(), lower: None, upper: None }),
            "int" => Some(MathNode::BigOp { symbol: "∫".into(), lower: None, upper: None }),
            "oint" => Some(MathNode::BigOp { symbol: "∮".into(), lower: None, upper: None }),
            "lim" => Some(MathNode::BigOp { symbol: "lim".into(), lower: None, upper: None }),
            "vec" | "hat" | "bar" | "overline" | "tilde" | "dot" | "ddot" => {
                let mark = if cmd == "overline" { "bar" } else { cmd.as_str() };
                let body = self.parse_arg();
                Some(MathNode::Accent {
                    mark: mark.to_string(),
                    body: Box::new(body),
                })
            }
            "text" | "mathrm" | "mathbf" | "mathsf" | "operatorname" => {
                let raw = self.parse_braced_raw();
                Some(MathNode::Symbol {
                    text: raw,
                    italic: false,
                })
            }
            "mathbb" => {
                let raw = self.parse_braced_raw();
                let mapped: String = raw
                    .chars()
                    .map(|c| match c {
                        'R' => 'ℝ', 'N' => 'ℕ', 'Z' => 'ℤ', 'Q' => 'ℚ', 'C' => 'ℂ',
                        other => other,
                    })
                    .collect();
                Some(MathNode::Symbol {
                    text: mapped,
                    italic: false,
                })
            }
            "left" => {
                let left = self.read_delim();
                let body = self.parse_seq(None);
                let right = if self.starts_with("\\right") {
                    self.pos += 6;
                    self.read_delim()
                } else {
                    String::new()
                };
                Some(MathNode::Delimited {
                    left,
                    right,
                    body: Box::new(body),
                })
            }
            "begin" => {
                let env = self.parse_braced_raw();
                let (left, right) = match env.as_str() {
                    "pmatrix" => ("(", ")"),
                    "bmatrix" => ("[", "]"),
                    "Bmatrix" => ("{", "}"),
                    "vmatrix" => ("|", "|"),
                    "Vmatrix" => ("‖", "‖"),
                    "cases" => ("{", "."),
                    _ => (".", "."),
                };
                let mut rows = Vec::new();
                let mut cur_row = Vec::new();
                while self.pos < self.chars.len() {
                    if self.starts_with("\\end{") {
                        self.pos += 4;
                        let _ = self.parse_braced_raw();
                        break;
                    }
                    let cell = self.parse_seq(None);
                    cur_row.push(cell);
                    if self.peek() == Some('&') {
                        self.pos += 1;
                    } else if self.starts_with("\\\\") {
                        self.pos += 2;
                        rows.push(std::mem::take(&mut cur_row));
                    } else if self.starts_with("\\end{") {
                        self.pos += 4;
                        let _ = self.parse_braced_raw();
                        break;
                    } else {
                        break;
                    }
                }
                if !cur_row.is_empty() {
                    rows.push(cur_row);
                }
                Some(MathNode::Matrix {
                    left: left.into(),
                    right: right.into(),
                    rows,
                })
            }
            "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "log" | "ln" | "exp" | "det"
            | "max" | "min" | "gcd" | "arg" => Some(MathNode::Symbol {
                text: format!("{cmd} "),
                italic: false,
            }),
            "," | ";" | ":" => Some(MathNode::Symbol { text: " ".into(), italic: false }),
            "quad" | "qquad" => Some(MathNode::Symbol { text: "  ".into(), italic: false }),
            "!" | "displaystyle" | "textstyle" => Some(MathNode::Symbol {
                text: String::new(),
                italic: false,
            }),
            other => {
                let mapped = latex_symbol(other);
                Some(MathNode::Symbol {
                    text: mapped,
                    italic: false,
                })
            }
        }
    }
}

fn latex_symbol(cmd: &str) -> String {
    match cmd {
        "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ",
        "epsilon" | "varepsilon" => "ε", "zeta" => "ζ", "eta" => "η",
        "theta" | "vartheta" => "θ", "iota" => "ι", "kappa" => "κ",
        "lambda" => "λ", "mu" => "μ", "nu" => "ν", "xi" => "ξ", "pi" => "π",
        "rho" => "ρ", "sigma" => "σ", "tau" => "τ", "phi" | "varphi" => "φ",
        "chi" => "χ", "psi" => "ψ", "omega" => "ω",
        "Gamma" => "Γ", "Delta" => "Δ", "Theta" => "Θ", "Lambda" => "Λ",
        "Pi" => "Π", "Sigma" => "Σ", "Phi" => "Φ", "Psi" => "Ψ", "Omega" => "Ω",
        "times" => " × ", "cdot" => " · ", "div" => " ÷ ", "pm" => " ± ", "mp" => " ∓ ",
        "leq" | "le" => " ≤ ", "geq" | "ge" => " ≥ ", "neq" | "ne" => " ≠ ",
        "approx" => " ≈ ", "equiv" => " ≡ ", "propto" => " ∝ ", "infty" => "∞",
        "partial" => "∂", "nabla" => "∇", "circ" | "degree" => "°",
        "to" | "rightarrow" => " → ", "leftarrow" => " ← ",
        "leftrightarrow" => " ↔ ", "rightleftharpoons" => " ⇌ ",
        "Rightarrow" | "implies" => " ⇒ ", "Leftrightarrow" | "iff" => " ⇔ ",
        "in" => " ∈ ", "notin" => " ∉ ", "subset" => " ⊂ ", "cup" => " ∪ ", "cap" => " ∩ ",
        "forall" => "∀", "exists" => "∃", "perp" => " ⊥ ", "parallel" => " ∥ ", "angle" => "∠",
        "{" => "{", "}" => "}", "%" => "%", "_" => "_",
        other => other,
    }
    .to_string()
}