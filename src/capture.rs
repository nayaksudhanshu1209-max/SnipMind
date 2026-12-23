use std::ffi::c_void;
use std::sync::Mutex;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetStockObject, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_OVER,
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE,
    DT_VCENTER, HBITMAP, HDC, HGDIOBJ, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, LoadCursorW, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    ShowWindow, TranslateMessage, HMENU, IDC_CROSS, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[derive(Debug, Clone)]
pub struct SnipImage {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit BGRA pixels (length == width * height * 4)
    pub bgra: Vec<u8>,
}

struct OverlayState {
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    full_bgra: Vec<u8>,
    orig_dc: HDC,
    orig_bmp: HBITMAP,
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    dragging: bool,
    start: POINT,
    current: POINT,
    result_rect: Option<RECT>,
}

unsafe impl Send for OverlayState {}

static OVERLAY: Mutex<Option<OverlayState>> = Mutex::new(None);

/// Freezes the virtual desktop, lets the user drag a crop rectangle, and returns the cropped BGRA image.
pub fn capture_snip_interactive() -> Option<SnipImage> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return None;
        }

        // Capture full virtual screen into a top-down 32-bit DIB section
        let screen_dc = GetDC(HWND::default());
        let orig_dc = CreateCompatibleDC(screen_dc);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh, // Negative = top-down row order
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let orig_bmp = CreateDIBSection(orig_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .ok()?;
        let old_orig = SelectObject(orig_dc, HGDIOBJ(orig_bmp.0));
        let _ = BitBlt(orig_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY);

        let byte_len = (vw as usize) * (vh as usize) * 4;
        let full_bgra = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len).to_vec();

        // Precompute darkened background bitmap once for tear-free 60fps overlay dragging
        let dim_dc = CreateCompatibleDC(screen_dc);
        let dim_bmp = CreateCompatibleBitmap(screen_dc, vw, vh);
        let old_dim = SelectObject(dim_dc, HGDIOBJ(dim_bmp.0));
        let _ = BitBlt(dim_dc, 0, 0, vw, vh, orig_dc, 0, 0, SRCCOPY);

        let black_dc = CreateCompatibleDC(screen_dc);
        let black_bmp = CreateCompatibleBitmap(screen_dc, 1, 1);
        let old_black = SelectObject(black_dc, HGDIOBJ(black_bmp.0));
        let black_brush = CreateSolidBrush(COLORREF(0x00000000));
        let unit_rc = RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        };
        FillRect(black_dc, &unit_rc, black_brush);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 120,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(dim_dc, 0, 0, vw, vh, black_dc, 0, 0, 1, 1, blend);

        let _ = SelectObject(black_dc, old_black);
        let _ = DeleteObject(HGDIOBJ(black_brush.0));
        let _ = DeleteObject(HGDIOBJ(black_bmp.0));
        let _ = DeleteDC(black_dc);
        let _ = ReleaseDC(HWND::default(), screen_dc);

        *OVERLAY.lock().unwrap() = Some(OverlayState {
            vx,
            vy,
            vw,
            vh,
            full_bgra,
            orig_dc,
            orig_bmp,
            dim_dc,
            dim_bmp,
            dragging: false,
            start: POINT::default(),
            current: POINT::default(),
            result_rect: None,
        });

        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("SnipMindOverlayClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("Snip"),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .ok()?;

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Extract crop & clean up GDI resources immediately
        let mut guard = OVERLAY.lock().unwrap();
        let state = guard.take()?;

        let _ = SelectObject(state.orig_dc, old_orig);
        let _ = DeleteObject(HGDIOBJ(state.orig_bmp.0));
        let _ = DeleteDC(state.orig_dc);

        let _ = SelectObject(state.dim_dc, old_dim);
        let _ = DeleteObject(HGDIOBJ(state.dim_bmp.0));
        let _ = DeleteDC(state.dim_dc);

        let rc = state.result_rect?;
        let left = rc.left.clamp(0, state.vw - 1);
        let top = rc.top.clamp(0, state.vh - 1);
        let right = rc.right.clamp(left + 1, state.vw);
        let bottom = rc.bottom.clamp(top + 1, state.vh);

        let cw = (right - left) as usize;
        let ch = (bottom - top) as usize;
        if cw < 6 || ch < 6 {
            return None;
        }

        let mut crop = vec![0u8; cw * ch * 4];
        let full_stride = (state.vw as usize) * 4;
        let crop_stride = cw * 4;
        for row in 0..ch {
            let src_off = (top as usize + row) * full_stride + (left as usize) * 4;
            let dst_off = row * crop_stride;
            crop[dst_off..dst_off + crop_stride]
                .copy_from_slice(&state.full_bgra[src_off..src_off + crop_stride]);
        }

        Some(SnipImage {
            x: state.vx + left,
            y: state.vy + top,
            width: cw as u32,
            height: ch as u32,
            bgra: crop,
        })
    }
}

fn normalized_rect(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(st) = OVERLAY.lock().unwrap().as_mut() {
                    st.dragging = true;
                    st.start = POINT { x, y };
                    st.current = POINT { x, y };
                }
                SetCapture(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut redraw = false;
                if let Some(st) = OVERLAY.lock().unwrap().as_mut() {
                    if st.dragging {
                        st.current = POINT { x, y };
                        redraw = true;
                    }
                }
                if redraw {
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(st) = OVERLAY.lock().unwrap().as_mut() {
                    if st.dragging {
                        st.dragging = false;
                        st.current = POINT { x, y };
                        st.result_rect = Some(normalized_rect(st.start, st.current));
                    }
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if let Some(st) = OVERLAY.lock().unwrap().as_ref() {
                    // Double-buffer paint to eliminate flicker
                    let mem_dc = CreateCompatibleDC(hdc);
                    let mem_bmp = CreateCompatibleBitmap(hdc, st.vw, st.vh);
                    let old_mem = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

                    // Draw dimmed desktop
                    let _ = BitBlt(mem_dc, 0, 0, st.vw, st.vh, st.dim_dc, 0, 0, SRCCOPY);

                    if st.dragging {
                        let rc = normalized_rect(st.start, st.current);
                        let rw = rc.right - rc.left;
                        let rh = rc.bottom - rc.top;
                        if rw > 0 && rh > 0 {
                            // Reveal crisp un-dimmed region inside selection
                            let _ = BitBlt(
                                mem_dc,
                                rc.left,
                                rc.top,
                                rw,
                                rh,
                                st.orig_dc,
                                rc.left,
                                rc.top,
                                SRCCOPY,
                            );

                            // Slate-blue border (#5B8DEF -> BGR 0xEF8D5B)
                            let pen = CreatePen(PS_SOLID, 2, COLORREF(0x00EF8D5B));
                            let old_pen = SelectObject(mem_dc, HGDIOBJ(pen.0));
                            let old_brush = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
                            let _ = windows::Win32::Graphics::Gdi::Rectangle(
                                mem_dc, rc.left, rc.top, rc.right, rc.bottom,
                            );
                            let _ = SelectObject(mem_dc, old_brush);
                            let _ = SelectObject(mem_dc, old_pen);
                            let _ = DeleteObject(HGDIOBJ(pen.0));

                            // Live W x H pixel badge
                            let badge_y = if rc.top > 28 { rc.top - 24 } else { rc.bottom + 6 };
                            let mut badge_rc = RECT {
                                left: rc.left,
                                top: badge_y,
                                right: rc.left + 104,
                                bottom: badge_y + 20,
                            };
                            let bg_brush = CreateSolidBrush(COLORREF(0x00221C18));
                            FillRect(mem_dc, &badge_rc, bg_brush);
                            let _ = DeleteObject(HGDIOBJ(bg_brush.0));

                            SetBkMode(mem_dc, TRANSPARENT);
                            SetTextColor(mem_dc, COLORREF(0x00F2EAE6));
                            let mut label: Vec<u16> =
                                format!("{} x {} px", rw, rh).encode_utf16().collect();
                            DrawTextW(
                                mem_dc,
                                &mut label,
                                &mut badge_rc,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                        }
                    }

                    let _ = BitBlt(hdc, 0, 0, st.vw, st.vh, mem_dc, 0, 0, SRCCOPY);
                    let _ = SelectObject(mem_dc, old_mem);
                    let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                    let _ = DeleteDC(mem_dc);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
