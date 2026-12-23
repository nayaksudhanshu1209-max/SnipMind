use crate::ai::{self, ChatMessage};
use crate::capture::{self, SnipImage};
use crate::config::{self, Config};
use crate::load_embedded_icon;
use crate::markdown::{self, CodeTokenKind, InlineSpan, MdBlock};
use crate::math::{self, MathTypesetter};
use crate::ocr::{self, OcrOutput};

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, InvalidateRect, SetBkColor, SetTextColor,
    ValidateRect, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_DONTCARE, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_ESCAPE, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, LoadCursorW, MoveWindow,
    PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CBN_SELCHANGE, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_WANTRETURN, HMENU, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOW, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEWHEEL,
    WM_PAINT, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const WM_OCR_DONE: u32 = WM_APP + 1;
const WM_AI_CHUNK: u32 = WM_APP + 2;
const WM_AI_DONE: u32 = WM_APP + 3;
const WM_AI_ERROR: u32 = WM_APP + 4;

const ID_OCR_EDIT: usize = 3001;
const ID_PROMPT_EDIT: usize = 3002;
const ID_BTN_SEND: usize = 3003;
const ID_BTN_COPY: usize = 3004;
const ID_BTN_PIN: usize = 3005;
const ID_BTN_RAW: usize = 3006;
const ID_BTN_TOGGLE_OCR: usize = 3007;
const ID_COMBO_MODEL: usize = 3008;
const ID_CHIP_SOLVE: usize = 3009;
const ID_CHIP_EXPLAIN: usize = 3010;
const ID_CHIP_FIX: usize = 3011;
const ID_CANVAS: usize = 3012;

#[derive(Clone)]
struct CopyHitbox {
    rect: D2D_RECT_F,
    code: String,
}

struct PopupState {
    cfg: Config,
    canvas_hwnd: HWND,
    ocr_edit: HWND,
    prompt_edit: HWND,
    btn_send: HWND,
    btn_copy: HWND,
    btn_pin: HWND,
    btn_raw: HWND,
    btn_toggle_ocr: HWND,
    combo_model: HWND,
    chip_solve: HWND,
    chip_explain: HWND,
    chip_fix: HWND,
    status_label: HWND,
    ui_font: HFONT,
    edit_bg_brush: HBRUSH,
    ocr_collapsed: bool,
    pinned: bool,
    raw_mode: bool,
    streaming: bool,
    cancel_flag: Arc<AtomicBool>,
    history: Vec<ChatMessage>,
    markdown_response: String,
    parsed_blocks: Vec<MdBlock>,
    scroll_y: f32,
    content_height: f32,
    auto_scroll: bool,
    code_copy_boxes: Vec<CopyHitbox>,
    // Direct2D + DirectWrite resources
    d2d_factory: Option<ID2D1Factory>,
    dwrite_factory: Option<IDWriteFactory>,
    render_target: Option<ID2D1HwndRenderTarget>,
}

unsafe impl Send for PopupState {}

static POPUP: Mutex<Option<PopupState>> = Mutex::new(None);
static PENDING_OCR: Mutex<Option<Result<OcrOutput, String>>> = Mutex::new(None);
static PENDING_CHUNKS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PENDING_ERR: Mutex<Option<String>> = Mutex::new(None);

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn get_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

fn set_window_text(hwnd: HWND, text: &str) {
    let w = to_wide_null(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn copy_to_clipboard(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(HWND::default()).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let ptr = GlobalLock(hmem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    const CF_UNICODETEXT: u32 = 13;
                    let _ = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

/// Entrypoint for `--ui`: runs snip selector, spawns one-shot `--ocr` worker, and shows the popup.
pub fn run_snip_and_popup() {
    let Some(snip) = capture::capture_snip_interactive() else {
        return;
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    show_popup_window(snip);

    unsafe {
        CoUninitialize();
    }
}

fn show_popup_window(snip: SnipImage) {
    let cfg = config::load_or_create();
    let w = cfg.ui.width.clamp(460, 1200);
    let h = cfg.ui.height.clamp(440, 1000);

    unsafe {
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let px = (snip.x + 24).clamp(16, (sw - w - 16).max(16));
        let py = (snip.y + 24).clamp(16, (sh - h - 16).max(16));

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let icon_big = load_embedded_icon(32);
        let icon_small = load_embedded_icon(16);

        let main_class = w!("SnipMindPopupClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: hinst.into(),
            hIcon: icon_big,
            hIconSm: icon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(0x001A1614)),
            lpszClassName: main_class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let canvas_class = w!("SnipMindD2DCanvas");
        let cwc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(canvas_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: canvas_class,
            ..Default::default()
        };
        RegisterClassExW(&cwc);

        let ex_style = if cfg.ui.always_on_top {
            WS_EX_TOPMOST
        } else {
            Default::default()
        };

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            main_class,
            w!("SnipMind"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            px,
            py,
            w,
            h,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) else {
            return;
        };

        let ui_font = CreateFontW(
            -14,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        );
        let edit_bg_brush = CreateSolidBrush(COLORREF(0x00261F1C));

        let make_ctrl = |cls: PCWSTR, text: PCWSTR, style: u32, id: usize| -> HWND {
            let child = CreateWindowExW(
                Default::default(),
                cls,
                text,
                WINDOW_STYLE(style),
                0,
                0,
                10,
                10,
                hwnd,
                HMENU(id as *mut _),
                hinst,
                None,
            )
            .unwrap_or_default();
            SendMessageW(child, WM_SETFONT, WPARAM(ui_font.0 as usize), LPARAM(1));
            child
        };

        let status_label = make_ctrl(
            w!("STATIC"),
            w!("Reading snip locally..."),
            (WS_CHILD | WS_VISIBLE).0,
            0,
        );
        let combo_model = make_ctrl(
            w!("COMBOBOX"),
            w!(""),
            (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | CBS_DROPDOWNLIST as u32,
            ID_COMBO_MODEL,
        );
        let btn_pin = make_ctrl(
            w!("BUTTON"),
            if cfg.ui.always_on_top {
                w!("Pinned")
            } else {
                w!("Pin")
            },
            (WS_CHILD | WS_VISIBLE).0,
            ID_BTN_PIN,
        );
        let btn_raw = make_ctrl(w!("BUTTON"), w!("Raw"), (WS_CHILD | WS_VISIBLE).0, ID_BTN_RAW);
        let btn_copy = make_ctrl(
            w!("BUTTON"),
            w!("Copy"),
            (WS_CHILD | WS_VISIBLE).0,
            ID_BTN_COPY,
        );
        let btn_toggle_ocr = make_ctrl(
            w!("BUTTON"),
            w!("Extracted Text (Hide)"),
            (WS_CHILD | WS_VISIBLE).0,
            ID_BTN_TOGGLE_OCR,
        );

        let ocr_edit = make_ctrl(
            w!("EDIT"),
            w!("Running local Pix2Text MFR 1.5 + PP-OCR..."),
            (WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | WS_TABSTOP).0
                | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
            ID_OCR_EDIT,
        );

        let chip_solve = make_ctrl(
            w!("BUTTON"),
            w!("Solve"),
            (WS_CHILD | WS_VISIBLE).0,
            ID_CHIP_SOLVE,
        );
        let chip_explain = make_ctrl(
            w!("BUTTON"),
            w!("Explain"),
            (WS_CHILD | WS_VISIBLE).0,
            ID_CHIP_EXPLAIN,
        );
        let chip_fix = make_ctrl(
            w!("BUTTON"),
            w!("Fix Code"),
            (WS_CHILD | WS_VISIBLE).0,
            ID_CHIP_FIX,
        );

        let prompt_edit = make_ctrl(
            w!("EDIT"),
            w!(""),
            (WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP).0
                | (ES_MULTILINE | ES_AUTOVSCROLL) as u32,
            ID_PROMPT_EDIT,
        );
        let btn_send = make_ctrl(
            w!("BUTTON"),
            w!("Send"),
            (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0,
            ID_BTN_SEND,
        );

        let canvas_hwnd = CreateWindowExW(
            Default::default(),
            canvas_class,
            w!(""),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            10,
            10,
            hwnd,
            HMENU(ID_CANVAS as *mut _),
            hinst,
            None,
        )
        .unwrap_or_default();

        // Populate OpenAI-compatible provider selector
        let mut active_idx = 0usize;
        for (i, p) in cfg.providers.iter().enumerate() {
            let label = to_wide_null(&format!("{} ({})", p.name, p.model));
            SendMessageW(
                combo_model,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(label.as_ptr() as isize),
            );
            if p.name.eq_ignore_ascii_case(&cfg.active_provider) {
                active_idx = i;
            }
        }
        SendMessageW(combo_model, CB_SETCURSEL, WPARAM(active_idx), LPARAM(0));

        let d2d_factory =
            D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok();
        let dwrite_factory =
            DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok();

        *POPUP.lock().unwrap() = Some(PopupState {
            pinned: cfg.ui.always_on_top,
            cfg,
            canvas_hwnd,
            ocr_edit,
            prompt_edit,
            btn_send,
            btn_copy,
            btn_pin,
            btn_raw,
            btn_toggle_ocr,
            combo_model,
            chip_solve,
            chip_explain,
            chip_fix,
            status_label,
            ui_font,
            edit_bg_brush,
            ocr_collapsed: false,
            raw_mode: false,
            streaming: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            history: Vec::new(),
            markdown_response: String::new(),
            parsed_blocks: Vec::new(),
            scroll_y: 0.0,
            content_height: 0.0,
            auto_scroll: true,
            code_copy_boxes: Vec::new(),
            d2d_factory,
            dwrite_factory,
            render_target: None,
        });

        layout_popup_controls(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        // Spawn one-shot `--ocr` worker off the UI thread; child exits immediately after OCR
        let hwnd_raw = hwnd.0 as isize;
        thread::spawn(move || {
            let res = ocr::run_ocr_in_subprocess(&snip);
            *PENDING_OCR.lock().unwrap() = Some(res);
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_OCR_DONE, WPARAM(0), LPARAM(0));
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 as u16 == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                if msg.wParam.0 as u16 == VK_RETURN.0 {
                    let is_prompt = POPUP
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|st| st.prompt_edit == msg.hwnd);
                    let shift_down = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    if is_prompt && !shift_down {
                        trigger_send_or_stop(hwnd, None);
                        continue;
                    }
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(st) = POPUP.lock().unwrap().take() {
            st.cancel_flag.store(true, Ordering::Relaxed);
            let _ = DeleteObject(HGDIOBJ(st.ui_font.0));
            let _ = DeleteObject(HGDIOBJ(st.edit_bg_brush.0));
        }
    }
}

fn layout_popup_controls(hwnd: HWND) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(320);
        let h = (rc.bottom - rc.top).max(320);

        let mut guard = POPUP.lock().unwrap();
        let Some(st) = guard.as_mut() else {
            return;
        };

        let pad = 10;
        let mut y = pad;

        // Top toolbar: Status | Model dropdown | Pin | Raw | Copy
        let btn_w = 56;
        let combo_w = 180.min((w - 280).max(110));
        let status_w = (w - pad * 2 - combo_w - btn_w * 3 - 24).max(80);
        let _ = MoveWindow(st.status_label, pad, y + 4, status_w, 22, true);
        let mut rx = pad + status_w + 6;
        let _ = MoveWindow(st.combo_model, rx, y, combo_w, 220, true);
        rx += combo_w + 6;
        let _ = MoveWindow(st.btn_pin, rx, y, btn_w, 26, true);
        rx += btn_w + 6;
        let _ = MoveWindow(st.btn_raw, rx, y, btn_w, 26, true);
        rx += btn_w + 6;
        let _ = MoveWindow(st.btn_copy, rx, y, btn_w, 26, true);
        y += 34;

        // Zone 1: Collapsible Extracted OCR Text
        let _ = MoveWindow(st.btn_toggle_ocr, pad, y, 170, 24, true);
        let _ = MoveWindow(st.chip_solve, w - pad - 216, y, 64, 24, true);
        let _ = MoveWindow(st.chip_explain, w - pad - 146, y, 68, 24, true);
        let _ = MoveWindow(st.chip_fix, w - pad - 72, y, 72, 24, true);
        y += 28;

        if st.ocr_collapsed {
            let _ = ShowWindow(st.ocr_edit, SW_HIDE);
        } else {
            let ocr_h = 105;
            let _ = ShowWindow(st.ocr_edit, SW_SHOW);
            let _ = MoveWindow(st.ocr_edit, pad, y, w - pad * 2, ocr_h, true);
            y += ocr_h + 8;
        }

        // Zone 2: Prompt Input + Send/Stop button
        let prompt_h = 46;
        let send_w = 78;
        let _ = MoveWindow(
            st.prompt_edit,
            pad,
            y,
            w - pad * 2 - send_w - 6,
            prompt_h,
            true,
        );
        let _ = MoveWindow(st.btn_send, w - pad - send_w, y, send_w, prompt_h, true);
        y += prompt_h + 8;

        // Zone 3: Direct2D + DirectWrite Response Canvas
        let canvas_h = (h - y - pad).max(80);
        let canvas_w = (w - pad * 2).max(100);
        let _ = MoveWindow(st.canvas_hwnd, pad, y, canvas_w, canvas_h, true);
        if let Some(rt) = &st.render_target {
            let _ = rt.Resize(&D2D_SIZE_U {
                width: canvas_w as u32,
                height: canvas_h as u32,
            });
        }
        let _ = InvalidateRect(st.canvas_hwnd, None, false);
    }
}

fn trigger_send_or_stop(hwnd: HWND, preset_prompt: Option<&str>) {
    let (provider, messages, cancel_flag, canvas_hwnd) = {
        let mut guard = POPUP.lock().unwrap();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if st.streaming {
            st.cancel_flag.store(true, Ordering::Relaxed);
            set_window_text(st.status_label, "Stopping...");
            return;
        }

        let ocr_text = get_window_text(st.ocr_edit);
        let user_prompt = preset_prompt
            .map(|s| s.to_string())
            .unwrap_or_else(|| get_window_text(st.prompt_edit));
        let final_prompt = if user_prompt.trim().is_empty() {
            st.cfg.default_prompt.clone()
        } else {
            user_prompt.trim().to_string()
        };

        if st.history.is_empty() {
            st.history.push(ChatMessage {
                role: "system".into(),
                content: st.cfg.system_prompt.clone(),
            });
            let first_user = if ocr_text.trim().is_empty() {
                final_prompt.clone()
            } else {
                format!(
                    "Extracted text/math from screen snip:\n\n{}\n\nUser request: {}",
                    ocr_text.trim(),
                    final_prompt
                )
            };
            st.history.push(ChatMessage {
                role: "user".into(),
                content: first_user,
            });
        } else {
            st.history.push(ChatMessage {
                role: "user".into(),
                content: final_prompt.clone(),
            });
            st.markdown_response.push_str("\n\n---\n\n");
        }

        // Auto-collapse OCR review box so the AI answer gets maximum space
        st.ocr_collapsed = true;
        set_window_text(st.btn_toggle_ocr, "Extracted Text (Show)");
        set_window_text(st.prompt_edit, "");
        set_window_text(st.btn_send, "Stop");
        st.streaming = true;
        st.auto_scroll = true;
        st.cancel_flag = Arc::new(AtomicBool::new(false));

        let idx = unsafe {
            SendMessageW(st.combo_model, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize
        };
        let Some(provider) = st.cfg.providers.get(idx).cloned() else {
            set_window_text(st.status_label, "No AI provider configured");
            st.streaming = false;
            set_window_text(st.btn_send, "Send");
            return;
        };

        set_window_text(st.status_label, &format!("Streaming via {}...", provider.name));
        (
            provider,
            st.history.clone(),
            st.cancel_flag.clone(),
            st.canvas_hwnd,
        )
    };

    layout_popup_controls(hwnd);
    unsafe {
        let _ = InvalidateRect(canvas_hwnd, None, false);
    }

    let hwnd_raw = hwnd.0 as isize;
    thread::spawn(move || {
        let res = ai::stream_chat_completion(&provider, &messages, &cancel_flag, |chunk| {
            PENDING_CHUNKS.lock().unwrap().push(chunk.to_string());
            unsafe {
                let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_AI_CHUNK, WPARAM(0), LPARAM(0));
            }
        });
        match res {
            Ok(()) => unsafe {
                let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_AI_DONE, WPARAM(0), LPARAM(0));
            },
            Err(err) => {
                *PENDING_ERR.lock().unwrap() = Some(err);
                unsafe {
                    let _ =
                        PostMessageW(HWND(hwnd_raw as *mut _), WM_AI_ERROR, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
    match msg {
        WM_SIZE => {
            layout_popup_controls(hwnd);
            LRESULT(0)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(0x00F2EAE6));
            SetBkColor(hdc, COLORREF(0x00261F1C));
            if let Some(st) = POPUP.lock().unwrap().as_ref() {
                return LRESULT(st.edit_bg_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_OCR_DONE => {
            if let Some(res) = PENDING_OCR.lock().unwrap().take() {
                if let Some(st) = POPUP.lock().unwrap().as_mut() {
                    match res {
                        Ok(out) => {
                            if let Some(warn) = out.warning {
                                set_window_text(st.ocr_edit, &warn);
                                set_window_text(st.status_label, "OCR setup needed");
                            } else {
                                set_window_text(st.ocr_edit, &out.text);
                                set_window_text(
                                    st.status_label,
                                    &format!(
                                        "Done in {:.2}s · {} eq",
                                        out.elapsed_ms as f32 / 1000.0,
                                        out.equation_count
                                    ),
                                );
                            }
                            let _ = SetFocus(st.prompt_edit);
                        }
                        Err(e) => {
                            set_window_text(st.ocr_edit, &format!("OCR error: {e}"));
                            set_window_text(st.status_label, "OCR failed");
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_AI_CHUNK => {
            let chunks: Vec<String> = {
                let mut q = PENDING_CHUNKS.lock().unwrap();
                std::mem::take(&mut *q)
            };
            if !chunks.is_empty() {
                let mut canvas = HWND::default();
                if let Some(st) = POPUP.lock().unwrap().as_mut() {
                    for c in chunks {
                        st.markdown_response.push_str(&c);
                    }
                    st.parsed_blocks = markdown::parse_markdown(&st.markdown_response);
                    canvas = st.canvas_hwnd;
                }
                if !canvas.0.is_null() {
                    let _ = InvalidateRect(canvas, None, false);
                }
            }
            LRESULT(0)
        }
        WM_AI_DONE => {
            if let Some(st) = POPUP.lock().unwrap().as_mut() {
                st.streaming = false;
                let reply = st.markdown_response.clone();
                st.history.push(ChatMessage {
                    role: "assistant".into(),
                    content: reply,
                });
                set_window_text(st.btn_send, "Send");
                set_window_text(st.status_label, "Ready for follow-up");
                let _ = SetFocus(st.prompt_edit);
            }
            LRESULT(0)
        }
        WM_AI_ERROR => {
            let err = PENDING_ERR.lock().unwrap().take().unwrap_or_default();
            let mut canvas = HWND::default();
            if let Some(st) = POPUP.lock().unwrap().as_mut() {
                st.streaming = false;
                st.markdown_response
                    .push_str(&format!("\n\n> **Error:** {err}\n"));
                st.parsed_blocks = markdown::parse_markdown(&st.markdown_response);
                set_window_text(st.btn_send, "Send");
                set_window_text(st.status_label, "Request failed");
                canvas = st.canvas_hwnd;
            }
            if !canvas.0.is_null() {
                let _ = InvalidateRect(canvas, None, false);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let notif = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_BTN_SEND => trigger_send_or_stop(hwnd, None),
                ID_CHIP_SOLVE => trigger_send_or_stop(
                    hwnd,
                    Some("Solve step-by-step and state the final answer clearly."),
                ),
                ID_CHIP_EXPLAIN => trigger_send_or_stop(
                    hwnd,
                    Some("Explain the concept and every step clearly."),
                ),
                ID_CHIP_FIX => trigger_send_or_stop(
                    hwnd,
                    Some("Find any bug or mistake and provide the corrected version."),
                ),
                ID_BTN_COPY => {
                    if let Some(st) = POPUP.lock().unwrap().as_ref() {
                        let txt = if st.markdown_response.is_empty() {
                            get_window_text(st.ocr_edit)
                        } else {
                            st.markdown_response.clone()
                        };
                        copy_to_clipboard(&txt);
                        set_window_text(st.status_label, "Copied to clipboard");
                    }
                }
                ID_BTN_PIN => {
                    if let Some(st) = POPUP.lock().unwrap().as_mut() {
                        st.pinned = !st.pinned;
                        let z = if st.pinned {
                            HWND_TOPMOST
                        } else {
                            HWND_NOTOPMOST
                        };
                        let _ = SetWindowPos(hwnd, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                        set_window_text(st.btn_pin, if st.pinned { "Pinned" } else { "Pin" });
                    }
                }
                ID_BTN_RAW => {
                    let mut canvas = HWND::default();
                    if let Some(st) = POPUP.lock().unwrap().as_mut() {
                        st.raw_mode = !st.raw_mode;
                        set_window_text(st.btn_raw, if st.raw_mode { "Pretty" } else { "Raw" });
                        canvas = st.canvas_hwnd;
                    }
                    if !canvas.0.is_null() {
                        let _ = InvalidateRect(canvas, None, false);
                    }
                }
                ID_BTN_TOGGLE_OCR => {
                    if let Some(st) = POPUP.lock().unwrap().as_mut() {
                        st.ocr_collapsed = !st.ocr_collapsed;
                        set_window_text(
                            st.btn_toggle_ocr,
                            if st.ocr_collapsed {
                                "Extracted Text (Show)"
                            } else {
                                "Extracted Text (Hide)"
                            },
                        );
                    }
                    layout_popup_controls(hwnd);
                }
                ID_COMBO_MODEL if notif == CBN_SELCHANGE => {
                    if let Some(st) = POPUP.lock().unwrap().as_mut() {
                        let idx = SendMessageW(st.combo_model, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
                            as usize;
                        if let Some(p) = st.cfg.providers.get(idx) {
                            st.cfg.active_provider = p.name.clone();
                            let _ = config::save(&st.cfg);
                        }
                    }
                }
                _ => {}
            }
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

// ============================================================================
// Direct2D + DirectWrite Rich Markdown, Hybrid Math & Native Vector Logo Canvas
// ============================================================================

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Draws the crisp native Direct2D SnipMind vector emblem (zero bitmap/PNG overhead).
unsafe fn draw_vector_logo_badge(
    rt: &ID2D1HwndRenderTarget,
    br_tile: &ID2D1SolidColorBrush,
    br_border: &ID2D1SolidColorBrush,
    br_accent: &ID2D1SolidColorBrush,
    br_text: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    size: f32,
) {
    unsafe {
    let tile = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: x,
            top: y,
            right: x + size,
            bottom: y + size,
        },
        radiusX: size * 0.24,
        radiusY: size * 0.24,
    };
    rt.FillRoundedRectangle(&tile, br_tile);
    rt.DrawRoundedRectangle(&tile, br_border, 1.2, None);

    // 4 snip viewfinder brackets
    let m = size * 0.20;
    let arm = size * 0.18;
    let stroke = (size * 0.065).max(1.4);
    let x0 = x + m;
    let y0 = y + m;
    let x1 = x + size - m;
    let y1 = y + size - m;

    // Top-left
    rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x0 + arm, y: y0 }, br_accent, stroke, None);
    rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x0, y: y0 + arm }, br_accent, stroke, None);
    // Top-right
    rt.DrawLine(D2D_POINT_2F { x: x1, y: y0 }, D2D_POINT_2F { x: x1 - arm, y: y0 }, br_accent, stroke, None);
    rt.DrawLine(D2D_POINT_2F { x: x1, y: y0 }, D2D_POINT_2F { x: x1, y: y0 + arm }, br_accent, stroke, None);
    // Bottom-left
    rt.DrawLine(D2D_POINT_2F { x: x0, y: y1 }, D2D_POINT_2F { x: x0 + arm, y: y1 }, br_accent, stroke, None);
    rt.DrawLine(D2D_POINT_2F { x: x0, y: y1 }, D2D_POINT_2F { x: x0, y: y1 - arm }, br_accent, stroke, None);
    // Bottom-right
    rt.DrawLine(D2D_POINT_2F { x: x1, y: y1 }, D2D_POINT_2F { x: x1 - arm, y: y1 }, br_accent, stroke, None);
    rt.DrawLine(D2D_POINT_2F { x: x1, y: y1 }, D2D_POINT_2F { x: x1, y: y1 - arm }, br_accent, stroke, None);

    // Centered Sigma (Σ) mark
    let sx0 = x + size * 0.36;
    let sx1 = x + size * 0.65;
    let sy0 = y + size * 0.34;
    let sy1 = y + size * 0.66;
    let smx = x + size * 0.53;
    let smy = y + size * 0.50;
    let sw = (size * 0.06).max(1.3);

    rt.DrawLine(D2D_POINT_2F { x: sx1, y: sy0 }, D2D_POINT_2F { x: sx0, y: sy0 }, br_text, sw, None);
    rt.DrawLine(D2D_POINT_2F { x: sx0, y: sy0 }, D2D_POINT_2F { x: smx, y: smy }, br_text, sw, None);
    rt.DrawLine(D2D_POINT_2F { x: smx, y: smy }, D2D_POINT_2F { x: sx0, y: sy1 }, br_text, sw, None);
    rt.DrawLine(D2D_POINT_2F { x: sx0, y: sy1 }, D2D_POINT_2F { x: sx1, y: sy1 }, br_text, sw, None);
    }
}

unsafe extern "system" fn canvas_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16) as i16 as f32;
            if let Some(st) = POPUP.lock().unwrap().as_mut() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let view_h = (rc.bottom - rc.top).max(1) as f32;
                let max_scroll = (st.content_height - view_h + 24.0).max(0.0);
                st.scroll_y = (st.scroll_y - delta * 0.45).clamp(0.0, max_scroll);
                st.auto_scroll = st.scroll_y >= max_scroll - 16.0;
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Some(st) = POPUP.lock().unwrap().as_ref() {
                for hb in &st.code_copy_boxes {
                    if x >= hb.rect.left
                        && x <= hb.rect.right
                        && y >= hb.rect.top
                        && y <= hb.rect.bottom
                    {
                        copy_to_clipboard(&hb.code);
                        set_window_text(st.status_label, "Code block copied");
                        break;
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_d2d_canvas(hwnd);
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    }
}

unsafe fn ensure_render_target(st: &mut PopupState, hwnd: HWND) -> Option<ID2D1HwndRenderTarget> {
    unsafe {
    if let Some(rt) = &st.render_target {
        return Some(rt.clone());
    }
    let factory = st.d2d_factory.as_ref()?;
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        ..Default::default()
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: (rc.right - rc.left).max(1) as u32,
            height: (rc.bottom - rc.top).max(1) as u32,
        },
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    let rt = factory.CreateHwndRenderTarget(&rt_props, &hwnd_props).ok()?;
    st.render_target = Some(rt.clone());
    Some(rt)
    }
}

unsafe fn paint_d2d_canvas(hwnd: HWND) {
    unsafe {
    let mut guard = POPUP.lock().unwrap();
    let Some(st) = guard.as_mut() else {
        return;
    };
    let Some(rt) = ensure_render_target(st, hwnd) else {
        return;
    };
    let Some(dwrite) = st.dwrite_factory.clone() else {
        return;
    };

    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let view_w = (rc.right - rc.left).max(1) as f32;
    let view_h = (rc.bottom - rc.top).max(1) as f32;
    let pad = 14.0f32;
    let max_w = (view_w - pad * 2.0 - 10.0).max(120.0);
    let base_fs = st.cfg.ui.font_size.clamp(11.0, 22.0);

    // Palette (Soft-Black Dark Mode + Slate Blue Accent)
    let Ok(br_text) = rt.CreateSolidColorBrush(&rgba(230, 234, 242, 1.0), None) else { return };
    let Ok(br_muted) = rt.CreateSolidColorBrush(&rgba(152, 162, 179, 1.0), None) else { return };
    let Ok(br_accent) = rt.CreateSolidColorBrush(&rgba(91, 141, 239, 1.0), None) else { return };
    let Ok(br_card) = rt.CreateSolidColorBrush(&rgba(28, 31, 38, 1.0), None) else { return };
    let Ok(br_code_bg) = rt.CreateSolidColorBrush(&rgba(20, 23, 29, 1.0), None) else { return };
    let Ok(br_border) = rt.CreateSolidColorBrush(&rgba(48, 54, 66, 1.0), None) else { return };
    let Ok(br_kw) = rt.CreateSolidColorBrush(&rgba(198, 120, 221, 1.0), None) else { return };
    let Ok(br_str) = rt.CreateSolidColorBrush(&rgba(152, 195, 121, 1.0), None) else { return };
    let Ok(br_num) = rt.CreateSolidColorBrush(&rgba(209, 154, 102, 1.0), None) else { return };
    let Ok(br_type) = rt.CreateSolidColorBrush(&rgba(229, 192, 123, 1.0), None) else { return };
    let Ok(br_cmt) = rt.CreateSolidColorBrush(&rgba(110, 118, 134, 1.0), None) else { return };

    let fmt_body = dwrite
        .CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            base_fs,
            w!("en-us"),
        )
        .ok();
    let fmt_h1 = dwrite
        .CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            base_fs + 5.0,
            w!("en-us"),
        )
        .ok();
    let fmt_h2 = dwrite
        .CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            base_fs + 2.5,
            w!("en-us"),
        )
        .ok();
    let fmt_code = dwrite
        .CreateTextFormat(
            w!("Consolas"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            base_fs - 1.0,
            w!("en-us"),
        )
        .ok();
    let fmt_small = dwrite
        .CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.5,
            w!("en-us"),
        )
        .ok();

    st.code_copy_boxes.clear();

    rt.BeginDraw();
    let clear_color = rgba(20, 22, 26, 1.0);
    rt.Clear(Some(&clear_color as *const _));

    let mut y = pad - st.scroll_y;
    let start_y = y;
    let math_ts = MathTypesetter::new(&dwrite);

    if st.markdown_response.is_empty() {
        // Native Direct2D brand emblem + wordmark header (no external PNG files needed)
        draw_vector_logo_badge(&rt, &br_card, &br_accent, &br_accent, &br_text, pad, y + 4.0, 38.0);
        if let Some(fh) = &fmt_h1 {
            draw_wrapped_text(&rt, &dwrite, fh, &br_text, "SnipMind", pad + 48.0, y + 4.0, max_w - 50.0);
        }
        if let Some(fs) = &fmt_small {
            draw_wrapped_text(&rt, &dwrite, fs, &br_accent, "LOCAL MATH OCR · HYBRID LATEX · OPENAI-COMPATIBLE", pad + 48.0, y + 27.0, max_w - 50.0);
        }
        y += 56.0;
        if let Some(fmt) = &fmt_body {
            draw_wrapped_text(
                &rt,
                &dwrite,
                fmt,
                &br_muted,
                "Review the extracted text/LaTeX above, type a prompt (or press Enter / click Solve), and the answer will stream here with typeset equations.",
                pad,
                y,
                max_w,
            );
        }
    } else if st.raw_mode {
        if let Some(fmt) = &fmt_code {
            let h = draw_wrapped_text(&rt, &dwrite, fmt, &br_text, &st.markdown_response, pad, y, max_w);
            y += h + 16.0;
        }
    } else {
        // Compact brand bar at top of response stream
        draw_vector_logo_badge(&rt, &br_card, &br_border, &br_accent, &br_text, pad, y, 20.0);
        if let Some(fs) = &fmt_small {
            draw_wrapped_text(&rt, &dwrite, fs, &br_muted, "SnipMind Answer", pad + 28.0, y + 3.0, 180.0);
        }
        y += 28.0;

        for block in &st.parsed_blocks {
            match block {
                MdBlock::Heading { level, spans } => {
                    let fmt = if *level <= 1 { fmt_h1.as_ref() } else { fmt_h2.as_ref() };
                    if let Some(f) = fmt {
                        let txt = flatten_spans_to_text(spans);
                        let h = draw_wrapped_text(&rt, &dwrite, f, &br_accent, &txt, pad, y, max_w);
                        y += h + 8.0;
                    }
                }
                MdBlock::Paragraph(spans) => {
                    if let Some(f) = &fmt_body {
                        y += draw_inline_spans(
                            &rt, &dwrite, f, &math_ts, &br_text, &br_accent, spans, pad, y, max_w,
                            base_fs,
                        );
                        y += 10.0;
                    }
                }
                MdBlock::ListItem {
                    ordered,
                    index,
                    indent,
                    spans,
                } => {
                    if let Some(f) = &fmt_body {
                        let ind_x = pad + (*indent as f32) * 16.0;
                        let bullet = if *ordered {
                            format!("{index}.")
                        } else {
                            "•".into()
                        };
                        draw_wrapped_text(&rt, &dwrite, f, &br_accent, &bullet, ind_x, y, 26.0);
                        let h = draw_inline_spans(
                            &rt,
                            &dwrite,
                            f,
                            &math_ts,
                            &br_text,
                            &br_accent,
                            spans,
                            ind_x + 22.0,
                            y,
                            (max_w - 22.0 - (*indent as f32) * 16.0).max(80.0),
                            base_fs,
                        );
                        y += h + 6.0;
                    }
                }
                MdBlock::Blockquote(spans) => {
                    if let Some(f) = &fmt_body {
                        let txt = flatten_spans_to_text(spans);
                        let h = measure_wrapped_text(&dwrite, f, &txt, max_w - 18.0);
                        let bar = D2D_RECT_F {
                            left: pad,
                            top: y,
                            right: pad + 3.0,
                            bottom: y + h + 4.0,
                        };
                        rt.FillRectangle(&bar, &br_accent);
                        draw_wrapped_text(
                            &rt,
                            &dwrite,
                            f,
                            &br_muted,
                            &txt,
                            pad + 12.0,
                            y + 2.0,
                            max_w - 18.0,
                        );
                        y += h + 12.0;
                    }
                }
                MdBlock::DisplayMath(latex) => {
                    let ast = math::parse_latex(latex);
                    let mut m_fs = base_fs + 3.5;
                    let mut mbox = math_ts.measure(&ast, m_fs, true);
                    if mbox.width > max_w - 28.0 && mbox.width > 1.0 {
                        let scale = ((max_w - 28.0) / mbox.width).clamp(0.55, 1.0);
                        m_fs *= scale;
                        mbox = math_ts.measure(&ast, m_fs, true);
                    }
                    let card_h = mbox.height() + 24.0;
                    let card_rc = D2D_RECT_F {
                        left: pad,
                        top: y,
                        right: pad + max_w,
                        bottom: y + card_h,
                    };
                    let rr = D2D1_ROUNDED_RECT {
                        rect: card_rc,
                        radiusX: 8.0,
                        radiusY: 8.0,
                    };
                    rt.FillRoundedRectangle(&rr, &br_card);
                    rt.DrawRoundedRectangle(&rr, &br_border, 1.0, None);

                    let mx = pad + ((max_w - mbox.width) * 0.5).max(12.0);
                    let baseline = y + 12.0 + mbox.ascent;
                    math_ts.draw(&rt, &br_text, &ast, mx, baseline, m_fs, true);
                    y += card_h + 12.0;
                }
                MdBlock::CodeBlock { lang, code } => {
                    if let (Some(fc), Some(fs)) = (&fmt_code, &fmt_small) {
                        let lines: Vec<&str> = code.lines().collect();
                        let line_h = base_fs + 4.0;
                        let header_h = 24.0;
                        let card_h = header_h + (lines.len().max(1) as f32) * line_h + 14.0;
                        let card_rc = D2D_RECT_F {
                            left: pad,
                            top: y,
                            right: pad + max_w,
                            bottom: y + card_h,
                        };
                        let rr = D2D1_ROUNDED_RECT {
                            rect: card_rc,
                            radiusX: 8.0,
                            radiusY: 8.0,
                        };
                        rt.FillRoundedRectangle(&rr, &br_code_bg);
                        rt.DrawRoundedRectangle(&rr, &br_border, 1.0, None);

                        let lbl = if lang.is_empty() { "code" } else { lang.as_str() };
                        draw_wrapped_text(&rt, &dwrite, fs, &br_muted, lbl, pad + 10.0, y + 5.0, 140.0);

                        let copy_rc = D2D_RECT_F {
                            left: pad + max_w - 54.0,
                            top: y + 3.0,
                            right: pad + max_w - 8.0,
                            bottom: y + 21.0,
                        };
                        let copy_rr = D2D1_ROUNDED_RECT {
                            rect: copy_rc,
                            radiusX: 4.0,
                            radiusY: 4.0,
                        };
                        rt.FillRoundedRectangle(&copy_rr, &br_card);
                        draw_wrapped_text(
                            &rt,
                            &dwrite,
                            fs,
                            &br_accent,
                            "Copy",
                            copy_rc.left + 8.0,
                            copy_rc.top + 1.0,
                            40.0,
                        );
                        st.code_copy_boxes.push(CopyHitbox {
                            rect: copy_rc,
                            code: code.clone(),
                        });

                        let mut cy = y + header_h + 4.0;
                        for line in lines {
                            let mut cx = pad + 10.0;
                            for tok in markdown::tokenize_code_line(line) {
                                let brush = match tok.kind {
                                    CodeTokenKind::Keyword => &br_kw,
                                    CodeTokenKind::StringLit => &br_str,
                                    CodeTokenKind::Number => &br_num,
                                    CodeTokenKind::TypeName => &br_type,
                                    CodeTokenKind::Comment => &br_cmt,
                                    CodeTokenKind::Plain => &br_text,
                                };
                                let tw = draw_single_span(&rt, &dwrite, fc, brush, &tok.text, cx, cy);
                                cx += tw;
                            }
                            cy += line_h;
                        }
                        y += card_h + 12.0;
                    }
                }
                MdBlock::Table { headers, rows } => {
                    if let Some(f) = &fmt_body {
                        let cols = headers.len().max(1);
                        let col_w = max_w / cols as f32;
                        let row_h = base_fs + 14.0;
                        let hdr_rc = D2D_RECT_F {
                            left: pad,
                            top: y,
                            right: pad + max_w,
                            bottom: y + row_h,
                        };
                        rt.FillRectangle(&hdr_rc, &br_card);
                        rt.DrawRectangle(&hdr_rc, &br_border, 1.0, None);
                        for (c, htxt) in headers.iter().enumerate() {
                            draw_wrapped_text(
                                &rt,
                                &dwrite,
                                f,
                                &br_accent,
                                htxt,
                                pad + c as f32 * col_w + 6.0,
                                y + 5.0,
                                col_w - 10.0,
                            );
                        }
                        y += row_h;
                        for row in rows {
                            let r_rc = D2D_RECT_F {
                                left: pad,
                                top: y,
                                right: pad + max_w,
                                bottom: y + row_h,
                            };
                            rt.DrawRectangle(&r_rc, &br_border, 0.8, None);
                            for (c, cell) in row.iter().take(cols).enumerate() {
                                draw_wrapped_text(
                                    &rt,
                                    &dwrite,
                                    f,
                                    &br_text,
                                    cell,
                                    pad + c as f32 * col_w + 6.0,
                                    y + 5.0,
                                    col_w - 10.0,
                                );
                            }
                            y += row_h;
                        }
                        y += 10.0;
                    }
                }
                MdBlock::Rule => {
                    rt.DrawLine(
                        D2D_POINT_2F { x: pad, y: y + 4.0 },
                        D2D_POINT_2F {
                            x: pad + max_w,
                            y: y + 4.0,
                        },
                        &br_border,
                        1.0,
                        None,
                    );
                    y += 14.0;
                }
            }
        }
    }

    st.content_height = (y - start_y).max(0.0);
    let max_scroll = (st.content_height - view_h + 24.0).max(0.0);
    if st.auto_scroll && st.streaming {
        st.scroll_y = max_scroll;
    }

    if max_scroll > 1.0 {
        let thumb_h = ((view_h / st.content_height) * view_h).clamp(28.0, view_h - 12.0);
        let thumb_y = (st.scroll_y / max_scroll) * (view_h - thumb_h - 8.0) + 4.0;
        let thumb = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: view_w - 7.0,
                top: thumb_y,
                right: view_w - 3.0,
                bottom: thumb_y + thumb_h,
            },
            radiusX: 2.0,
            radiusY: 2.0,
        };
        rt.FillRoundedRectangle(&thumb, &br_border);
    }

    if rt.EndDraw(None, None).is_err() {
        st.render_target = None;
    }
    }
}

fn flatten_spans_to_text(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    for s in spans {
        match s {
            InlineSpan::Text(t)
            | InlineSpan::Bold(t)
            | InlineSpan::Italic(t)
            | InlineSpan::Code(t)
            | InlineSpan::InlinePrettyMath(t) => out.push_str(t),
            InlineSpan::InlineComplexMath(t) => out.push_str(&markdown::inline_latex_to_pretty(t)),
        }
    }
    out
}

unsafe fn draw_inline_spans(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    math_ts: &MathTypesetter<'_>,
    br_text: &ID2D1SolidColorBrush,
    br_accent: &ID2D1SolidColorBrush,
    spans: &[InlineSpan],
    x: f32,
    y: f32,
    max_w: f32,
    base_fs: f32,
) -> f32 {
    unsafe {
    let has_complex = spans
        .iter()
        .any(|s| matches!(s, InlineSpan::InlineComplexMath(_)));

    if !has_complex {
        let mut combined = String::new();
        let mut bold_ranges = Vec::new();
        let mut italic_ranges = Vec::new();
        let mut code_ranges = Vec::new();
        let mut pos_u16 = 0u32;

        for s in spans {
            let chunk = match s {
                InlineSpan::Text(t) | InlineSpan::InlinePrettyMath(t) => t.as_str(),
                InlineSpan::Bold(t) => {
                    let len = t.encode_utf16().count() as u32;
                    bold_ranges.push((pos_u16, len));
                    t.as_str()
                }
                InlineSpan::Italic(t) => {
                    let len = t.encode_utf16().count() as u32;
                    italic_ranges.push((pos_u16, len));
                    t.as_str()
                }
                InlineSpan::Code(t) => {
                    let len = t.encode_utf16().count() as u32;
                    code_ranges.push((pos_u16, len));
                    t.as_str()
                }
                InlineSpan::InlineComplexMath(_) => "",
            };
            combined.push_str(chunk);
            pos_u16 += chunk.encode_utf16().count() as u32;
        }

        let wide: Vec<u16> = combined.encode_utf16().collect();
        if let Ok(layout) = dwrite.CreateTextLayout(&wide, fmt, max_w, 4000.0) {
            for (start, length) in bold_ranges {
                let r = DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length,
                };
                let _ = layout.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, r);
            }
            for (start, length) in italic_ranges {
                let r = DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length,
                };
                let _ = layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, r);
            }
            for (start, length) in code_ranges {
                let r = DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length,
                };
                let _ = layout.SetFontFamilyName(w!("Consolas"), r);
                let _ = layout.SetDrawingEffect(br_accent, r);
            }
            rt.DrawTextLayout(
                D2D_POINT_2F { x, y },
                &layout,
                br_text,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() {
                return m.height;
            }
        }
        return base_fs + 4.0;
    }

    let mut cy = y;
    let mut text_buf = Vec::new();
    for sp in spans {
        match sp {
            InlineSpan::InlineComplexMath(latex) => {
                if !text_buf.is_empty() {
                    cy += draw_inline_spans(
                        rt, dwrite, fmt, math_ts, br_text, br_accent, &text_buf, x, cy, max_w,
                        base_fs,
                    ) + 4.0;
                    text_buf.clear();
                }
                let ast = math::parse_latex(latex);
                let mbox = math_ts.measure(&ast, base_fs + 1.0, false);
                math_ts.draw(
                    rt,
                    br_text,
                    &ast,
                    x + 8.0,
                    cy + mbox.ascent,
                    base_fs + 1.0,
                    false,
                );
                cy += mbox.height() + 5.0;
            }
            other => text_buf.push(other.clone()),
        }
    }
    if !text_buf.is_empty() {
        cy += draw_inline_spans(
            rt, dwrite, fmt, math_ts, br_text, br_accent, &text_buf, x, cy, max_w, base_fs,
        );
    }
    cy - y
    }
}

unsafe fn draw_wrapped_text(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    x: f32,
    y: f32,
    max_w: f32,
) -> f32 {
    unsafe {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if let Ok(layout) = dwrite.CreateTextLayout(&wide, fmt, max_w, 4000.0) {
        rt.DrawTextLayout(
            D2D_POINT_2F { x, y },
            &layout,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        let mut m = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut m).is_ok() {
            return m.height;
        }
    }
    18.0
    }
}

unsafe fn measure_wrapped_text(
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
) -> f32 {
    unsafe {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if let Ok(layout) = dwrite.CreateTextLayout(&wide, fmt, max_w, 4000.0) {
        let mut m = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut m).is_ok() {
            return m.height;
        }
    }
    18.0
    }
}

unsafe fn draw_single_span(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    x: f32,
    y: f32,
) -> f32 {
    unsafe {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if let Ok(layout) = dwrite.CreateTextLayout(&wide, fmt, 4000.0, 40.0) {
        rt.DrawTextLayout(
            D2D_POINT_2F { x, y },
            &layout,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        let mut m = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut m).is_ok() {
            return m.widthIncludingTrailingWhitespace;
        }
    }
    0.0
    }
}

// ============================================================================
// Lightweight Native Win32 Settings Window (--settings)
// ============================================================================

struct SettingsState {
    cfg: Config,
    selected: usize,
    combo_prov: HWND,
    edit_hotkey: HWND,
    edit_base_url: HWND,
    edit_api_key: HWND,
    edit_model: HWND,
    edit_default_prompt: HWND,
    status: HWND,
    font: HFONT,
}
unsafe impl Send for SettingsState {}
static SETTINGS: Mutex<Option<SettingsState>> = Mutex::new(None);

const ID_SET_COMBO: usize = 4001;
const ID_SET_SAVE: usize = 4002;
const ID_SET_CLOSE: usize = 4003;

pub fn run_settings_window() {
    let cfg = config::load_or_create();
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let icon_big = load_embedded_icon(32);
        let icon_small = load_embedded_icon(16);

        let cls = w!("SnipMindSettingsClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            hIcon: icon_big,
            hIconSm: icon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(0x00F4F4F4)),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            cls,
            w!("SnipMind Settings"),
            WS_OVERLAPPEDWINDOW,
            240,
            180,
            500,
            380,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) else {
            return;
        };

        let font = CreateFontW(
            -14,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        );

        let add = |c: PCWSTR, t: PCWSTR, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize| {
            let hctl = CreateWindowExW(
                Default::default(),
                c,
                t,
                WINDOW_STYLE(style),
                x,
                y,
                w,
                h,
                hwnd,
                HMENU(id as *mut _),
                hinst,
                None,
            )
            .unwrap_or_default();
            SendMessageW(hctl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            hctl
        };

        let lbl = (WS_CHILD | WS_VISIBLE).0;
        let edt = (WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32;

        add(w!("STATIC"), w!("Hotkey:"), lbl, 16, 18, 100, 22, 0);
        let edit_hotkey = add(w!("EDIT"), w!(""), edt, 125, 16, 335, 24, 0);

        add(w!("STATIC"), w!("Provider:"), lbl, 16, 54, 100, 22, 0);
        let combo_prov = add(
            w!("COMBOBOX"),
            w!(""),
            (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | CBS_DROPDOWNLIST as u32,
            125,
            52,
            335,
            180,
            ID_SET_COMBO,
        );

        add(w!("STATIC"), w!("Base URL:"), lbl, 16, 92, 100, 22, 0);
        let edit_base_url = add(w!("EDIT"), w!(""), edt, 125, 90, 335, 24, 0);

        add(w!("STATIC"), w!("API Key:"), lbl, 16, 128, 100, 22, 0);
        let edit_api_key = add(w!("EDIT"), w!(""), edt, 125, 126, 335, 24, 0);

        add(w!("STATIC"), w!("Model:"), lbl, 16, 164, 100, 22, 0);
        let edit_model = add(w!("EDIT"), w!(""), edt, 125, 162, 335, 24, 0);

        add(w!("STATIC"), w!("Default Prompt:"), lbl, 16, 200, 100, 22, 0);
        let edit_default_prompt = add(w!("EDIT"), w!(""), edt, 125, 198, 335, 24, 0);

        let status = add(
            w!("STATIC"),
            w!("Tip: Right-click tray -> Reload Hotkey after changing hotkey."),
            lbl,
            16,
            244,
            444,
            22,
            0,
        );
        add(
            w!("BUTTON"),
            w!("Save"),
            (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0,
            290,
            286,
            80,
            30,
            ID_SET_SAVE,
        );
        add(
            w!("BUTTON"),
            w!("Close"),
            (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0,
            380,
            286,
            80,
            30,
            ID_SET_CLOSE,
        );

        let mut selected = 0usize;
        for (i, p) in cfg.providers.iter().enumerate() {
            let wn = to_wide_null(&p.name);
            SendMessageW(
                combo_prov,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wn.as_ptr() as isize),
            );
            if p.name.eq_ignore_ascii_case(&cfg.active_provider) {
                selected = i;
            }
        }
        SendMessageW(combo_prov, CB_SETCURSEL, WPARAM(selected), LPARAM(0));

        set_window_text(edit_hotkey, &cfg.hotkey);
        set_window_text(edit_default_prompt, &cfg.default_prompt);
        if let Some(p) = cfg.providers.get(selected) {
            set_window_text(edit_base_url, &p.base_url);
            set_window_text(edit_api_key, &p.api_key);
            set_window_text(edit_model, &p.model);
        }

        *SETTINGS.lock().unwrap() = Some(SettingsState {
            cfg,
            selected,
            combo_prov,
            edit_hotkey,
            edit_base_url,
            edit_api_key,
            edit_model,
            edit_default_prompt,
            status,
            font,
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(st) = SETTINGS.lock().unwrap().take() {
            let _ = DeleteObject(HGDIOBJ(st.font.0));
        }
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
    match msg {
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let notif = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_SET_COMBO if notif == CBN_SELCHANGE => {
                    if let Some(st) = SETTINGS.lock().unwrap().as_mut() {
                        if let Some(prev) = st.cfg.providers.get_mut(st.selected) {
                            prev.base_url = get_window_text(st.edit_base_url);
                            prev.api_key = get_window_text(st.edit_api_key);
                            prev.model = get_window_text(st.edit_model);
                        }
                        let idx = SendMessageW(st.combo_prov, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
                            as usize;
                        st.selected = idx;
                        if let Some(p) = st.cfg.providers.get(idx) {
                            set_window_text(st.edit_base_url, &p.base_url);
                            set_window_text(st.edit_api_key, &p.api_key);
                            set_window_text(st.edit_model, &p.model);
                        }
                    }
                }
                ID_SET_SAVE => {
                    if let Some(st) = SETTINGS.lock().unwrap().as_mut() {
                        st.cfg.hotkey = get_window_text(st.edit_hotkey);
                        st.cfg.default_prompt = get_window_text(st.edit_default_prompt);
                        if let Some(p) = st.cfg.providers.get_mut(st.selected) {
                            p.base_url = get_window_text(st.edit_base_url);
                            p.api_key = get_window_text(st.edit_api_key);
                            p.model = get_window_text(st.edit_model);
                            st.cfg.active_provider = p.name.clone();
                        }
                        match config::save(&st.cfg) {
                            Ok(()) => set_window_text(st.status, "Saved to config.toml!"),
                            Err(e) => set_window_text(st.status, &e),
                        }
                    }
                }
                ID_SET_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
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
