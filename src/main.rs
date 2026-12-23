#![windows_subsystem = "windows"]

mod ai;
mod capture;
mod config;
mod markdown;
mod math;
mod ocr;
mod ui;

use std::env;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, ShellExecuteW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, LoadImageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, HICON,
    HMENU, IDI_APPLICATION, IMAGE_ICON, LR_SHARED, MF_SEPARATOR, MF_STRING, MSG, SW_SHOWNORMAL,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_OVERLAPPED,
};

const APP_ICON_ID: usize = 1;
const HOTKEY_ID: i32 = 1001;
const WM_TRAY_ICON: u32 = WM_APP + 10;
const ID_TRAY_SNIP: usize = 2001;
const ID_TRAY_SETTINGS: usize = 2002;
const ID_TRAY_OPEN_CONFIG: usize = 2003;
const ID_TRAY_OPEN_MODELS: usize = 2004;
const ID_TRAY_RELOAD_HOTKEY: usize = 2005;
const ID_TRAY_EXIT: usize = 2006;

fn main() {
    let args: Vec<String> = env::args().collect();

    // Role 3: One-shot OCR worker (~0.5-2s lifetime, then exits to release 100% ONNX RAM)
    if args.iter().any(|a| a == "--ocr") {
        ocr::run_worker_stdio();
        return;
    }

    // Enable crisp Per-Monitor V2 DPI awareness for UI & snip overlay
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Role 2: Interactive Snip Overlay + Direct2D/DirectWrite Popup (exits on Esc/Close)
    if args.iter().any(|a| a == "--ui") {
        ui::run_snip_and_popup();
        return;
    }

    // Lightweight native Win32 Settings window (exits on Close)
    if args.iter().any(|a| a == "--settings") {
        ui::run_settings_window();
        return;
    }

    // Role 1: Ultra-lightweight Background Daemon (~1-1.5 MB RAM, 0% CPU)
    // Never initializes Direct2D, DirectWrite, TLS/HTTPS, or ONNX Runtime.
    run_background_daemon();
}

pub fn load_embedded_icon(size: i32) -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(
            HINSTANCE(hinst.0),
            PCWSTR(APP_ICON_ID as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        )
        .ok()
        .map(|h| HICON(h.0))
        .unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default())
    }
}

fn spawn_self(arg: &str) {
    if let Ok(exe) = env::current_exe() {
        let _ = Command::new(exe).arg(arg).spawn();
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn open_path_in_shell(path: &std::path::Path) {
    let wide = to_wide_null(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn register_configured_hotkey(hwnd: HWND) {
    let cfg = config::load_or_create();
    let (mods, vk) = config::parse_hotkey(&cfg.hotkey);
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
        let _ = RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk);
    }
}

fn run_background_daemon() {
    unsafe {
        // Prevent duplicate background daemon instances
        let mutex = CreateMutexW(None, true, w!("Local\\SnipMindDaemonSingleInstance")).ok();
        if let Some(hmutex) = mutex {
            if windows::Win32::Foundation::GetLastError()
                == windows::Win32::Foundation::ERROR_ALREADY_EXISTS
            {
                let _ = CloseHandle(hmutex);
                return;
            }
        }

        // Ensure config.toml and models/ directory exist on first run
        let cfg = config::load_or_create();
        let models_dir = config::exe_dir().join(&cfg.ocr.models_dir);
        let _ = std::fs::create_dir_all(&models_dir);

        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("SnipMindDaemonClass");
        let app_icon_big = load_embedded_icon(32);
        let app_icon_small = load_embedded_icon(16);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(daemon_wnd_proc),
            hInstance: hinstance.into(),
            hIcon: app_icon_big,
            hIconSm: app_icon_small,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class_name,
            w!("SnipMind"),
            WS_OVERLAPPED,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .unwrap_or_default();

        if hwnd.0.is_null() {
            if let Some(hmutex) = mutex {
                let _ = CloseHandle(hmutex);
            }
            return;
        }

        // Register system tray icon using the embedded 16x16 SnipMind icon
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: app_icon_small,
            ..Default::default()
        };
        let tip = format!("SnipMind ({})", cfg.hotkey);
        for (i, ch) in tip.encode_utf16().take(127).enumerate() {
            nid.szTip[i] = ch;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        register_configured_hotkey(hwnd);

        // Idle message loop: blocks in kernel with 0.0% CPU
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        if let Some(hmutex) = mutex {
            let _ = CloseHandle(hmutex);
        }
    }
}

unsafe extern "system" fn daemon_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_ID {
                    spawn_self("--ui");
                }
                LRESULT(0)
            }
            WM_TRAY_ICON => {
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == WM_LBUTTONDBLCLK {
                    spawn_self("--ui");
                } else if event == WM_RBUTTONUP {
                    show_tray_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_TRAY_SNIP => spawn_self("--ui"),
                    ID_TRAY_SETTINGS => spawn_self("--settings"),
                    ID_TRAY_OPEN_CONFIG => open_path_in_shell(&config::config_path()),
                    ID_TRAY_OPEN_MODELS => {
                        let cfg = config::load_or_create();
                        let dir = config::exe_dir().join(&cfg.ocr.models_dir);
                        let _ = std::fs::create_dir_all(&dir);
                        open_path_in_shell(&dir);
                    }
                    ID_TRAY_RELOAD_HOTKEY => register_configured_hotkey(hwnd),
                    ID_TRAY_EXIT => {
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

unsafe fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SNIP, w!("Snip Now"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_CONFIG, w!("Open config.toml"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_MODELS, w!("Open models folder"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_RELOAD_HOTKEY, w!("Reload Hotkey"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, w!("Exit SnipMind"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}
