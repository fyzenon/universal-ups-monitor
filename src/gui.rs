//! Native Win32 window and taskbar (notification area) icon.
//!
//! The GUI runs on the main thread and owns the message loop. The monitor runs
//! on a worker thread and sends snapshots through a channel. The tray icon
//! shows the state:
//!
//! - red: the UPS is not connected (or the reading is stale)
//! - yellow: the UPS is connected but automatic shutdown is off
//! - green: the UPS is connected and automatic shutdown is on
//!
//! Closing the window hides it; the tray icon stays. Right-click gives
//! "Open GUI" and "Exit Monitor".

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetDC,
    GetStockObject, InvalidateRect, LineTo, MoveToEx, PatBlt, ReleaseDC, RoundRect, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
    FF_DONTCARE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HGDIOBJ, HFONT, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, TRANSPARENT, WHITE_BRUSH, WHITENESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::SS_LEFT;
use windows_sys::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetDlgCtrlID,
    GetDlgItem, GetMessageW, GetWindowLongPtrW, GetWindowTextW, KillTimer, LoadCursorW,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TrackPopupMenu, TranslateMessage,
    BS_AUTOCHECKBOX, BS_OWNERDRAW, CREATESTRUCTW, ES_AUTOHSCROLL, GWLP_USERDATA, ICONINFO,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDOK, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_OKCANCEL,
    MF_STRING, MSG, SW_HIDE, SW_SHOW, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM,
    WM_LBUTTONUP, WM_NCCREATE,     WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WM_SETICON, WM_TIMER, WNDCLASSW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

use crate::config::Config;
use crate::model::Reading;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHUTDOWN_DONE: u32 = WM_APP + 3;
const TIMER_ID: usize = 1;
const TRAY_ID: u32 = 1;

const ID_OPEN: usize = 1001;
const ID_EXIT: usize = 1002;

const ID_STATUS: usize = 100;
const ID_AC: usize = 101;
const ID_ON_BATTERY: usize = 102;
const ID_CHARGE: usize = 103;
const ID_RUNTIME: usize = 104;
const ID_INPUT: usize = 105;
const ID_OUTPUT: usize = 106;
const ID_LOAD: usize = 107;
const ID_DEVICE: usize = 108;
const ID_UPDATED: usize = 109;
const ID_AUTO: usize = 110;
const ID_THRESHOLD: usize = 111;
const ID_DELAY: usize = 112;
const ID_WARNING: usize = 113;
const ID_DRY_RUN: usize = 114;
const ID_ENABLE: usize = 115;
const ID_SAVE: usize = 116;
const ID_LATCH: usize = 117;
const ID_READ_STATE: usize = 118;
const ID_SECTION: usize = 119;
const ID_PENDING: usize = 120;
const ID_SHUTDOWN_NOW: usize = 2000;
const ID_CANCEL_SHUTDOWN: usize = 2001;

const CLASS_MAIN: &str = "UpsMonitorMain";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    NotConnected,
    AutoOff,
    Good,
}

impl TrayState {
    pub fn color(self) -> u32 {
        match self {
            Self::NotConnected => 0x0000_00E0, // red (COLORREF is 0x00BBGGRR)
            Self::AutoOff => 0x0000_D8E8,      // yellow
            Self::Good => 0x0020_B020,         // green
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NotConnected => "UPS not connected",
            Self::AutoOff => "Auto-shutdown off",
            Self::Good => "Everything good",
        }
    }
}

/// Pick the tray color from the two facts that matter.
pub fn tray_state(connected: bool, auto_shutdown: bool) -> TrayState {
    if !connected {
        TrayState::NotConnected
    } else if auto_shutdown {
        TrayState::Good
    } else {
        TrayState::AutoOff
    }
}

/// What the monitor sends to the GUI.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub reading: Reading,
    pub read_state: String,
    pub latch: bool,
    pub auto_shutdown: bool,
    pub tray: TrayState,
    pub shutdown_pending: bool,
    pub notice: Option<String>,
}

/// What the GUI sends to the monitor.
#[derive(Debug, Clone)]
pub enum Command {
    SaveConfig(Config),
    ShutdownNow,
    CancelShutdown,
    Exit,
}

struct Fonts {
    title: HFONT,
    subtitle: HFONT,
    label: HFONT,
    value: HFONT,
    status: HFONT,
    button: HFONT,
}

impl Fonts {
    fn new() -> Self {
        Self {
            title: make_font(-26, FW_SEMIBOLD),
            subtitle: make_font(-14, FW_NORMAL),
            label: make_font(-14, FW_NORMAL),
            value: make_font(-16, FW_SEMIBOLD),
            status: make_font(-20, FW_BOLD),
            button: make_font(-15, FW_SEMIBOLD),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for font in [
                self.title,
                self.subtitle,
                self.label,
                self.value,
                self.status,
                self.button,
            ] {
                if !font.is_null() {
                    DeleteObject(font as HGDIOBJ);
                }
            }
        }
    }
}

fn make_font(height: i32, weight: u32) -> HFONT {
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            wide("Segoe UI").as_ptr(),
        )
    }
}

struct App {
    hwnd: HWND,
    config: Config,
    config_path: PathBuf,
    snapshot: Option<Snapshot>,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    tray_added: bool,
    icons: [Option<isize>; 3],
    tray_state: Option<TrayState>,
    tray_tip: String,
    fonts: Fonts,
    shutting_down: Arc<AtomicBool>,
}

impl App {
    fn icon_for(&self, state: TrayState) -> isize {
        let idx = match state {
            TrayState::NotConnected => 0,
            TrayState::AutoOff => 1,
            TrayState::Good => 2,
        };
        self.icons[idx].unwrap_or(0)
    }

    fn set_tray(&mut self, state: TrayState, tip: &str) -> bool {
        let icon = self.icon_for(state);
        let mut nid = notify_data(self.hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.hIcon = icon as *mut c_void;
        set_tip(&mut nid, tip);
        let msg = if self.tray_added { NIM_MODIFY } else { NIM_ADD };
        let ok = unsafe { Shell_NotifyIconW(msg, &nid) } != 0;
        if ok {
            self.tray_added = true;
            self.tray_state = Some(state);
            self.tray_tip = tip.to_string();
            unsafe {
                SendMessageW(self.hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
                SendMessageW(self.hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
            }
        }
        ok
    }

    fn remove_tray(&mut self) {
        if self.tray_added {
            let nid = notify_data(self.hwnd);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.tray_added = false;
        }
    }

    fn show_window(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
    }

    fn hide_window(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn show_menu(&self) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            AppendMenuW(menu, MF_STRING, ID_OPEN, wide("Open GUI").as_ptr());
            AppendMenuW(menu, MF_STRING, ID_EXIT, wide("Exit Monitor").as_ptr());
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(self.hwnd);
            TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                std::ptr::null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
        }
    }

    fn update_labels(&self) {
        let Some(s) = self.snapshot.as_ref() else {
            set_text(self.hwnd, ID_STATUS, "Waiting for the first reading...");
            set_text(self.hwnd, ID_READ_STATE, "");
            return;
        };
        let r = &s.reading;
        set_text(self.hwnd, ID_STATUS, &r.summary().to_string());
        set_text(self.hwnd, ID_READ_STATE, &s.read_state);
        set_text(self.hwnd, ID_DEVICE, &format!("Device: {}", r.device.label()));
        set_text(self.hwnd, ID_AC, &bool_value(&r.ac_present));
        set_text(self.hwnd, ID_ON_BATTERY, &bool_value(&r.on_battery));
        set_text(
            self.hwnd,
            ID_CHARGE,
            &match r.charge_percent.value() {
                Some(v) => format!("{v}%"),
                None => unavailable(&r.charge_percent),
            },
        );
        set_text(
            self.hwnd,
            ID_RUNTIME,
            &match r.runtime_seconds.value() {
                Some(v) => format!("{:.1} min", v as f64 / 60.0),
                None => unavailable(&r.runtime_seconds),
            },
        );
        set_text(
            self.hwnd,
            ID_INPUT,
            &match r.input_voltage.value() {
                Some(v) => format!("{v} V"),
                None => unavailable(&r.input_voltage),
            },
        );
        set_text(
            self.hwnd,
            ID_OUTPUT,
            &match r.output_voltage.value() {
                Some(v) => format!("{v} V"),
                None => unavailable(&r.output_voltage),
            },
        );
        set_text(
            self.hwnd,
            ID_LOAD,
            &match r.load_percent.value() {
                Some(v) => format!("{v}%"),
                None => unavailable(&r.load_percent),
            },
        );
        let updated = crate::logging::now_string(false);
        let time = updated.split(' ').nth(1).unwrap_or(&updated);
        set_text(self.hwnd, ID_UPDATED, time);
        set_text(
            self.hwnd,
            ID_LATCH,
            &format!(
                "Shutdown latch: {}",
                if s.latch { "engaged" } else { "not engaged" }
            ),
        );
        self.update_pending_controls();
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
            let status = GetDlgItem(self.hwnd, ID_STATUS as i32);
            if !status.is_null() {
                InvalidateRect(status, std::ptr::null(), 1);
            }
        }
    }

    fn update_pending_controls(&self) {
        let pending = self
            .snapshot
            .as_ref()
            .map(|s| s.shutdown_pending)
            .unwrap_or(false);
        unsafe {
            let cancel = GetDlgItem(self.hwnd, ID_CANCEL_SHUTDOWN as i32);
            if !cancel.is_null() {
                ShowWindow(cancel, if pending { SW_SHOW } else { SW_HIDE });
                EnableWindow(cancel, if pending { 1 } else { 0 });
            }
            let shutdown = GetDlgItem(self.hwnd, ID_SHUTDOWN_NOW as i32);
            if !shutdown.is_null() {
                EnableWindow(shutdown, if pending { 0 } else { 1 });
            }
            let label = GetDlgItem(self.hwnd, ID_PENDING as i32);
            if !label.is_null() {
                ShowWindow(label, if pending { SW_SHOW } else { SW_HIDE });
            }
        }
    }

    fn load_form(&self) {
        let c = &self.config;
        set_text(
            self.hwnd,
            ID_THRESHOLD,
            &c.shutdown_threshold_percent
                .map(|v| v.to_string())
                .unwrap_or_else(|| "off".to_string()),
        );
        set_text(self.hwnd, ID_DELAY, &c.shutdown_delay_seconds.to_string());
        set_text(
            self.hwnd,
            ID_WARNING,
            &c.shutdown_warning_seconds.to_string(),
        );
        set_check(self.hwnd, ID_AUTO, c.shutdown_threshold_percent.is_some());
        set_check(self.hwnd, ID_DRY_RUN, c.dry_run);
        set_check(self.hwnd, ID_ENABLE, c.enable_shutdown);
    }

    fn read_form(&self) -> Result<Config, String> {
        let mut c = self.config.clone();
        if get_check(self.hwnd, ID_AUTO) {
            let threshold = get_text(self.hwnd, ID_THRESHOLD);
            let threshold = threshold.trim();
            c.shutdown_threshold_percent =
                if matches!(threshold, "off" | "none" | "disabled" | "") {
                    None
                } else {
                    let n: u8 = threshold.parse().map_err(|_| {
                        "Threshold must be a whole number from 1 to 100, or off.".to_string()
                    })?;
                    if !(1..=100).contains(&n) {
                        return Err(
                            "Threshold must be a whole number from 1 to 100, or off.".to_string()
                        );
                    }
                    Some(n)
                };
        } else {
            c.shutdown_threshold_percent = None;
        }
        c.shutdown_delay_seconds =
            parse_seconds(&get_text(self.hwnd, ID_DELAY), "Delay", 86_400)?;
        c.shutdown_warning_seconds =
            parse_seconds(&get_text(self.hwnd, ID_WARNING), "Warning period", 3_600)?;
        c.dry_run = get_check(self.hwnd, ID_DRY_RUN);
        c.enable_shutdown = get_check(self.hwnd, ID_ENABLE);
        c.validate()?;
        Ok(c)
    }

    fn save(&mut self) {
        let c = match self.read_form() {
            Ok(c) => c,
            Err(e) => {
                message(self.hwnd, &e, "Settings not saved", MB_OK | MB_ICONERROR);
                return;
            }
        };
        if c.shutdown_threshold_percent.is_some() && c.enable_shutdown && !c.dry_run {
            let answer = message(
                self.hwnd,
                "Real shutdown will be enabled. Windows will shut down when the battery is low.\n\nContinue?",
                "Enable real shutdown?",
                MB_OKCANCEL | MB_ICONWARNING,
            );
            if answer != IDOK {
                return;
            }
        }
        if let Err(e) = save_config(&self.config_path, &c) {
            message(
                self.hwnd,
                &format!("Cannot write {}: {e}", self.config_path.display()),
                "Settings not saved",
                MB_OK | MB_ICONERROR,
            );
            return;
        }
        self.config = c.clone();
        let _ = self.tx.send(Command::SaveConfig(c));
        self.load_form();
        message(self.hwnd, "Settings saved.", "UPS Monitor", MB_OK);
    }

    fn request_shutdown(&mut self) {
        let pending = self
            .snapshot
            .as_ref()
            .map(|s| s.shutdown_pending)
            .unwrap_or(false);
        if pending || self.shutting_down.load(Ordering::SeqCst) {
            message(
                self.hwnd,
                "A shutdown is already pending.",
                "UPS Monitor",
                MB_OK | MB_ICONWARNING,
            );
            return;
        }
        let answer = message(
            self.hwnd,
            "Shut down Windows now?",
            "UPS Monitor",
            MB_OKCANCEL | MB_ICONWARNING,
        );
        if answer == IDOK {
            self.shutting_down.store(true, Ordering::SeqCst);
            let _ = self.tx.send(Command::ShutdownNow);
        }
    }

    fn cancel_shutdown(&mut self) {
        let _ = self.tx.send(Command::CancelShutdown);
        unsafe {
            let button = GetDlgItem(self.hwnd, ID_CANCEL_SHUTDOWN as i32);
            if !button.is_null() {
                EnableWindow(button, 0);
            }
        }
    }

    fn exit(&mut self) {
        let _ = self.tx.send(Command::Exit);
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

fn parse_seconds(text: &str, name: &str, max: u64) -> Result<u64, String> {
    let n: u64 = text
        .trim()
        .parse()
        .map_err(|_| format!("{name} must be a whole number of seconds."))?;
    if n > max {
        return Err(format!("{name} must be 0 to {max} seconds."));
    }
    Ok(n)
}

fn bool_value(field: &crate::model::Field<bool>) -> String {
    match field.value() {
        Some(true) => "Yes".to_string(),
        Some(false) => "No".to_string(),
        None => unavailable(field),
    }
}

fn unavailable<T: Copy>(field: &crate::model::Field<T>) -> String {
    format!("unavailable ({})", field.reason().unwrap_or("no value"))
}

fn save_config(path: &PathBuf, c: &Config) -> std::io::Result<()> {
    let text = format!(
        "# ups-monitor configuration\n\
         # Written by the GUI. Comments are not kept.\n\
         \n\
         poll_interval_seconds = {}\n\
         stale_after_seconds = {}\n\
         shutdown_threshold_percent = {}\n\
         shutdown_delay_seconds = {}\n\
         shutdown_warning_seconds = {}\n\
         dry_run = {}\n\
         enable_shutdown = {}\n\
         latch_reset_seconds = {}\n\
         log_path = {}\n\
         status_path = {}\n",
        c.poll_interval_seconds,
        c.stale_after_seconds,
        c.shutdown_threshold_percent
            .map(|v| v.to_string())
            .unwrap_or_else(|| "off".to_string()),
        c.shutdown_delay_seconds,
        c.shutdown_warning_seconds,
        c.dry_run,
        c.enable_shutdown,
        c.latch_reset_seconds,
        c.log_path.display(),
        c.status_path.display(),
    );
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Run the GUI. Blocks until the user exits the monitor.
pub fn run(
    config: Config,
    config_path: PathBuf,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    shutting_down: Arc<AtomicBool>,
) -> Result<(), String> {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());

        let icons = [
            make_icon(TrayState::NotConnected),
            make_icon(TrayState::AutoOff),
            make_icon(TrayState::Good),
        ];
        if icons.iter().any(|i| i.is_none()) {
            return Err("cannot create the taskbar icons".to_string());
        }

        let main_class = wide(CLASS_MAIN);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(main_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icons[2].unwrap_or(0) as *mut c_void,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: main_class.as_ptr(),
        };
        if RegisterClassW(&wc) == 0 {
            return Err(format!(
                "RegisterClassW failed (Windows error {})",
                GetLastError()
            ));
        }

        let mut app = Box::new(App {
            hwnd: std::ptr::null_mut(),
            config,
            config_path,
            snapshot: None,
            tx,
            rx,
            tray_added: false,
            icons,
            tray_state: None,
            tray_tip: String::new(),
            fonts: Fonts::new(),
            shutting_down,
        });

        let title = wide("UPS Monitor");
        let hwnd = CreateWindowExW(
            0,
            main_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            100,
            100,
            640,
            700,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            &*app as *const App as *const c_void,
        );
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW failed (Windows error {})",
                GetLastError()
            ));
        }
        app.hwnd = hwnd;
        MAIN_HWND.store(hwnd as isize, Ordering::SeqCst);
        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);

        let app = &mut *app_ptr;
        create_controls(hwnd, hinstance, &app.fonts);
        app.load_form();
        app.update_labels();
        app.update_pending_controls();
        if !app.set_tray(TrayState::NotConnected, "UPS Monitor - waiting for UPS") {
            return Err(format!(
                "Shell_NotifyIconW failed (Windows error {})",
                GetLastError()
            ));
        }
        SetTimer(hwnd, TIMER_ID, 1000, None);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        MAIN_HWND.store(0, Ordering::SeqCst);
    }
    Ok(())
}

unsafe fn create_controls(hwnd: HWND, hinstance: *mut c_void, fonts: &Fonts) {
    let label = WS_CHILD | WS_VISIBLE | SS_LEFT;
    let edit = WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL as u32;
    let check = WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX as u32;
    let button = WS_CHILD | WS_VISIBLE | BS_OWNERDRAW as u32;
    let hidden_button = WS_CHILD | BS_OWNERDRAW as u32;
    let hidden_label = WS_CHILD | SS_LEFT;

    add_control(
        hwnd,
        hinstance,
        fonts.status,
        ID_STATUS,
        "STATIC",
        "Waiting for the first reading...",
        label,
        48,
        78,
        560,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_READ_STATE,
        "STATIC",
        "",
        label,
        48,
        104,
        560,
        20,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "AC present",
        label,
        24,
        148,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_AC,
        "STATIC",
        "-",
        label,
        150,
        146,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "On battery",
        label,
        330,
        148,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_ON_BATTERY,
        "STATIC",
        "-",
        label,
        456,
        146,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Battery charge",
        label,
        24,
        176,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_CHARGE,
        "STATIC",
        "-",
        label,
        150,
        174,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Runtime",
        label,
        330,
        176,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_RUNTIME,
        "STATIC",
        "-",
        label,
        456,
        174,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Input voltage",
        label,
        24,
        204,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_INPUT,
        "STATIC",
        "-",
        label,
        150,
        202,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Output voltage",
        label,
        330,
        204,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_OUTPUT,
        "STATIC",
        "-",
        label,
        456,
        202,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Load",
        label,
        24,
        232,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_LOAD,
        "STATIC",
        "-",
        label,
        150,
        230,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Updated",
        label,
        330,
        232,
        120,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_UPDATED,
        "STATIC",
        "-",
        label,
        456,
        230,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DEVICE,
        "STATIC",
        "Device: -",
        label,
        24,
        264,
        560,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LATCH,
        "STATIC",
        "Shutdown latch: not engaged",
        label,
        24,
        286,
        560,
        20,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_SECTION,
        "STATIC",
        "Automatic shutdown",
        label,
        24,
        328,
        300,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_AUTO,
        "BUTTON",
        "Enable automatic shutdown",
        check,
        24,
        356,
        300,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Shut down at or below (%)",
        label,
        24,
        388,
        220,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_THRESHOLD,
        "EDIT",
        "off",
        edit,
        250,
        384,
        80,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Delay (seconds)",
        label,
        24,
        420,
        220,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DELAY,
        "EDIT",
        "0",
        edit,
        250,
        416,
        80,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        0,
        "STATIC",
        "Warning (seconds)",
        label,
        24,
        452,
        220,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_WARNING,
        "EDIT",
        "30",
        edit,
        250,
        448,
        80,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DRY_RUN,
        "BUTTON",
        "Dry run (log only, do not shut down)",
        check,
        24,
        486,
        400,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_ENABLE,
        "BUTTON",
        "Enable real shutdown",
        check,
        24,
        512,
        400,
        22,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_SAVE,
        "BUTTON",
        "Save settings",
        button,
        24,
        560,
        150,
        34,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_SHUTDOWN_NOW,
        "BUTTON",
        "Shut down now",
        button,
        186,
        560,
        150,
        34,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_CANCEL_SHUTDOWN,
        "BUTTON",
        "Cancel shutdown",
        hidden_button,
        348,
        560,
        170,
        34,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_PENDING,
        "STATIC",
        "Shutdown pending. Click Cancel shutdown to stop it.",
        hidden_label,
        24,
        604,
        560,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.subtitle,
        0,
        "STATIC",
        "Closing this window hides it to the taskbar.",
        label,
        24,
        632,
        560,
        20,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_control(
    hwnd: HWND,
    hinstance: *mut c_void,
    font: HFONT,
    id: usize,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let class_w = wide(class);
    let text_w = wide(text);
    let child = CreateWindowExW(
        0,
        class_w.as_ptr(),
        text_w.as_ptr(),
        style,
        x,
        y,
        w,
        h,
        hwnd,
        id as *mut c_void,
        hinstance,
        std::ptr::null(),
    );
    if !child.is_null() {
        SendMessageW(child, WM_SETFONT, font as WPARAM, 1);
    }
}

unsafe extern "system" fn main_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let app_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if app_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *app_ptr;

    match msg {
        WM_CLOSE => {
            app.hide_window();
            0
        }
        WM_DESTROY => {
            app.remove_tray();
            KillTimer(hwnd, TIMER_ID);
            for icon in app.icons.iter().flatten() {
                DestroyIcon(*icon as *mut c_void);
            }
            drop(Box::from_raw(app_ptr));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect);
            let white = CreateSolidBrush(0x00FF_FFFF);
            FillRect(hdc, &rect, white);
            DeleteObject(white as HGDIOBJ);

            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, 0x0020_2020);
            let old = SelectObject(hdc, app.fonts.title as HGDIOBJ);
            let mut r = RECT {
                left: 24,
                top: 14,
                right: 600,
                bottom: 46,
            };
            DrawTextW(
                hdc,
                wide("UPS Monitor").as_ptr(),
                -1,
                &mut r,
                DT_LEFT | DT_SINGLELINE,
            );
            SelectObject(hdc, old);

            SetTextColor(hdc, 0x0070_7070);
            let old = SelectObject(hdc, app.fonts.subtitle as HGDIOBJ);
            let mut r = RECT {
                left: 24,
                top: 46,
                right: 600,
                bottom: 66,
            };
            DrawTextW(
                hdc,
                wide("CyberPower SX650U").as_ptr(),
                -1,
                &mut r,
                DT_LEFT | DT_SINGLELINE,
            );
            SelectObject(hdc, old);

            let color = app.tray_state.map(|s| s.color()).unwrap_or(0x0000_00C0);
            let brush = CreateSolidBrush(color);
            let pen = CreatePen(PS_SOLID as i32, 1, color);
            let old_brush = SelectObject(hdc, brush as HGDIOBJ);
            let old_pen = SelectObject(hdc, pen as HGDIOBJ);
            Ellipse(hdc, 24, 86, 36, 98);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(brush as HGDIOBJ);
            DeleteObject(pen as HGDIOBJ);

            let pen = CreatePen(PS_SOLID as i32, 1, 0x00E0_E0E0);
            let old_pen = SelectObject(hdc, pen as HGDIOBJ);
            for y in [132, 314, 544] {
                MoveToEx(hdc, 24, y, std::ptr::null_mut());
                LineTo(hdc, 600, y);
            }
            SelectObject(hdc, old_pen);
            DeleteObject(pen as HGDIOBJ);

            EndPaint(hwnd, &ps);
            0
        }
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            let id = GetDlgCtrlID(lparam as HWND);
            let color = if id == ID_PENDING as i32 {
                0x0000_00C0
            } else if id == ID_STATUS as i32
                || id == ID_AC as i32
                || id == ID_ON_BATTERY as i32
                || id == ID_CHARGE as i32
                || id == ID_RUNTIME as i32
                || id == ID_INPUT as i32
                || id == ID_OUTPUT as i32
                || id == ID_LOAD as i32
                || id == ID_UPDATED as i32
                || id == ID_SECTION as i32
            {
                0x0020_2020
            } else {
                0x0060_6060
            };
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, color);
            GetStockObject(WHITE_BRUSH) as LRESULT
        }
        WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, 0x0020_2020);
            GetStockObject(WHITE_BRUSH) as LRESULT
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            SetBkColor(hdc, 0x00FF_FFFF);
            SetTextColor(hdc, 0x0020_2020);
            GetStockObject(WHITE_BRUSH) as LRESULT
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            let id = dis.CtlID as usize;
            let (normal, pressed, text_color, label) = match id {
                ID_SAVE => (0x00EB_6325, 0x00D8_4E1D, 0x00FF_FFFF, "Save settings"),
                ID_SHUTDOWN_NOW => (0x0026_26DC, 0x001C_1CB9, 0x00FF_FFFF, "Shut down now"),
                ID_CANCEL_SHUTDOWN => (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, "Cancel shutdown"),
                _ => return 0,
            };
            let disabled = dis.itemState & ODS_DISABLED != 0;
            let selected = dis.itemState & ODS_SELECTED != 0;
            let bg = if disabled {
                0x00F6_F4F3
            } else if selected {
                pressed
            } else {
                normal
            };
            let fg = if disabled { 0x00AF_A39C } else { text_color };
            let brush = CreateSolidBrush(bg);
            let pen = CreatePen(PS_SOLID as i32, 1, bg);
            let old_brush = SelectObject(dis.hDC, brush as HGDIOBJ);
            let old_pen = SelectObject(dis.hDC, pen as HGDIOBJ);
            RoundRect(
                dis.hDC,
                dis.rcItem.left,
                dis.rcItem.top,
                dis.rcItem.right,
                dis.rcItem.bottom,
                10,
                10,
            );
            SelectObject(dis.hDC, old_brush);
            SelectObject(dis.hDC, old_pen);
            DeleteObject(brush as HGDIOBJ);
            DeleteObject(pen as HGDIOBJ);

            SetBkMode(dis.hDC, TRANSPARENT as i32);
            SetTextColor(dis.hDC, fg);
            let old_font = SelectObject(dis.hDC, app.fonts.button as HGDIOBJ);
            let mut r = dis.rcItem;
            DrawTextW(
                dis.hDC,
                wide(label).as_ptr(),
                -1,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(dis.hDC, old_font);
            1
        }
        WM_TIMER => {
            if wparam == TIMER_ID {
                let mut got_snapshot = false;
                let mut notice = None;
                while let Ok(mut snapshot) = app.rx.try_recv() {
                    notice = snapshot.notice.take();
                    app.snapshot = Some(snapshot);
                    got_snapshot = true;
                }
                if got_snapshot {
                    app.update_labels();
                    let update = app.snapshot.as_ref().map(|s| {
                        let mut tip =
                            format!("UPS Monitor - {} ({})", s.tray.label(), s.read_state);
                        if s.shutdown_pending {
                            tip.push_str(" - shutdown pending");
                        }
                        (s.tray, tip)
                    });
                    if let Some((tray, tip)) = update {
                        if app.tray_state != Some(tray) || app.tray_tip != tip {
                            app.set_tray(tray, &tip);
                        }
                    }
                }
                if let Some(n) = notice {
                    app.shutting_down.store(false, Ordering::SeqCst);
                    message(app.hwnd, &n, "UPS Monitor", MB_OK | MB_ICONWARNING);
                }
            }
            0
        }
        WM_SHUTDOWN_DONE => {
            app.shutting_down.store(false, Ordering::SeqCst);
            message(
                hwnd,
                "The shutdown request was sent. Windows will shut down after the warning period.\n\nTo cancel it, click Cancel shutdown.",
                "UPS Monitor",
                MB_OK | MB_ICONWARNING,
            );
            0
        }
        WM_TRAY => {
            let event = lparam as u32;
            if event == WM_LBUTTONUP {
                app.show_window();
            } else if event == WM_RBUTTONUP {
                app.show_menu();
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            match id {
                ID_OPEN => app.show_window(),
                ID_EXIT => app.exit(),
                ID_SAVE => app.save(),
                ID_SHUTDOWN_NOW => app.request_shutdown(),
                ID_CANCEL_SHUTDOWN => app.cancel_shutdown(),
                _ => {}
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uCallbackMessage = WM_TRAY;
    nid
}

fn set_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    let units: Vec<u16> = tip.encode_utf16().take(127).collect();
    for (i, u) in units.iter().enumerate() {
        nid.szTip[i] = *u;
    }
    nid.szTip[units.len()] = 0;
}

/// Draw a filled circle icon in the state color.
fn make_icon(state: TrayState) -> Option<isize> {
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let color = CreateCompatibleBitmap(screen, 16, 16);
        let mask = CreateBitmap(16, 16, 1, 1, std::ptr::null());
        ReleaseDC(std::ptr::null_mut(), screen);
        if dc.is_null() || color.is_null() || mask.is_null() {
            if !dc.is_null() {
                DeleteDC(dc);
            }
            if !color.is_null() {
                DeleteObject(color as HGDIOBJ);
            }
            if !mask.is_null() {
                DeleteObject(mask as HGDIOBJ);
            }
            return None;
        }

        let old = SelectObject(dc, color as HGDIOBJ);
        let brush = CreateSolidBrush(state.color());
        let old_brush = SelectObject(dc, brush as HGDIOBJ);
        Ellipse(dc, 1, 1, 15, 15);
        SelectObject(dc, old_brush);
        DeleteObject(brush as HGDIOBJ);
        SelectObject(dc, old);

        let old = SelectObject(dc, mask as HGDIOBJ);
        PatBlt(dc, 0, 0, 16, 16, WHITENESS);
        let black = CreateSolidBrush(0);
        let old_brush = SelectObject(dc, black as HGDIOBJ);
        Ellipse(dc, 1, 1, 15, 15);
        SelectObject(dc, old_brush);
        DeleteObject(black as HGDIOBJ);
        SelectObject(dc, old);

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color as HGDIOBJ);
        DeleteObject(mask as HGDIOBJ);
        DeleteDC(dc);
        if icon.is_null() {
            None
        } else {
            Some(icon as isize)
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_text(hwnd: HWND, id: usize, text: &str) {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if !child.is_null() {
            SetWindowTextW(child, wide(text).as_ptr());
        }
    }
}

fn get_text(hwnd: HWND, id: usize) -> String {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if child.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(child, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    }
}

fn set_check(hwnd: HWND, id: usize, checked: bool) {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if !child.is_null() {
            let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
            SendMessageW(child, 0x00F1, state as WPARAM, 0); // BM_SETCHECK
        }
    }
}

fn get_check(hwnd: HWND, id: usize) -> bool {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if child.is_null() {
            return false;
        }
        SendMessageW(child, 0x00F0, 0, 0) == BST_CHECKED as LRESULT // BM_GETCHECK
    }
}

fn message(hwnd: HWND, text: &str, title: &str, style: u32) -> i32 {
    unsafe { MessageBoxW(hwnd, wide(text).as_ptr(), wide(title).as_ptr(), style) }
}

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Show a startup or monitor error in a message box. The GUI has no console,
/// so this is the only visible error path.
pub fn show_error(text: &str) {
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide("UPS Monitor").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Post a "shutdown request accepted" message to the GUI thread.
pub fn post_shutdown_done() {
    let hwnd = MAIN_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_SHUTDOWN_DONE, 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_colors_are_red_yellow_green() {
        assert_eq!(TrayState::NotConnected.color(), 0x0000_00E0);
        assert_eq!(TrayState::AutoOff.color(), 0x0000_D8E8);
        assert_eq!(TrayState::Good.color(), 0x0020_B020);
    }

    #[test]
    fn tray_state_follows_connection_and_auto_shutdown() {
        assert_eq!(tray_state(false, true), TrayState::NotConnected);
        assert_eq!(tray_state(true, false), TrayState::AutoOff);
        assert_eq!(tray_state(true, true), TrayState::Good);
    }

    #[test]
    fn save_config_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "ups-monitor-gui-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ups-monitor.conf");
        let mut c = Config::default();
        c.shutdown_threshold_percent = Some(25);
        c.shutdown_delay_seconds = 10;
        c.shutdown_warning_seconds = 20;
        c.dry_run = false;
        c.enable_shutdown = true;
        save_config(&path, &c).unwrap();
        let loaded = Config::from_file(&path).unwrap();
        assert_eq!(loaded, c);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
