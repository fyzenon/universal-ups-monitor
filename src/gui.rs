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
use std::time::Instant;

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetDC,
    GetStockObject, InvalidateRect, LineTo, MoveToEx, PatBlt, ReleaseDC, RoundRect, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, FF_DONTCARE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HGDIOBJ, HFONT,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT, WHITE_BRUSH, WHITENESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::SS_LEFT;
use windows_sys::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos,
    GetDlgCtrlID,
    GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
    IsDialogMessageW, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, MessageBoxW,
    PostMessageW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TrackPopupMenu, TranslateMessage, BS_AUTOCHECKBOX, BS_OWNERDRAW, CB_ADDSTRING, CB_GETCURSEL,
    CB_SETCURSEL, CBS_DROPDOWNLIST, CREATESTRUCTW, ES_AUTOHSCROLL, ES_NUMBER, GWLP_USERDATA,
    ICONINFO,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDCANCEL, IDOK, MB_ICONERROR, MB_OK, MF_STRING, MSG, SW_HIDE,
    SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_GETICON, WM_KEYDOWN,
    WM_LBUTTONUP, WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WM_SETICON, WM_TIMER,
    WNDCLASSW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_MINIMIZEBOX,
    SM_CXSCREEN, SM_CYSCREEN, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::config::Config;
use crate::ui::{Command, Snapshot, TrayState};
use crate::update::{UpdateEvent, UpdateHandle};

fn tray_color(state: TrayState) -> u32 {
    match state {
        TrayState::NotConnected => 0x0000_00E0, // red (COLORREF is 0x00BBGGRR)
        TrayState::AutoOff => 0x0000_D8E8,      // yellow
        TrayState::Good => 0x0020_B020,         // green
    }
}

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHUTDOWN_DONE: u32 = WM_APP + 3;
const WM_SNAPSHOT: u32 = WM_APP + 4;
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
const ID_SAVE: usize = 116;
const ID_READ_STATE: usize = 118;
const ID_SECTION: usize = 119;
const ID_PENDING: usize = 120;
const ID_MODE: usize = 121;
const ID_START_WITH_WINDOWS: usize = 122;
const ID_START_MINIMIZED: usize = 123;
const ID_THRESHOLD_UNIT: usize = 124;
const ID_UPDATE_AUTO: usize = 125;
const ID_UPDATE_CHECK: usize = 126;
const ID_UPDATE_STATUS: usize = 127;
const ID_UPDATE_SECTION: usize = 128;
const ID_DEBUG_SECTION: usize = 129;
const ID_DEBUG_LOGGING: usize = 130;
const ID_DEBUG_NOTE: usize = 131;
const ID_MENU: usize = 132;
const ID_MENU_ITEM: usize = 133;
const ID_SETTINGS_HEADING: usize = 134;
const ID_BACK: usize = 135;
const ID_LABEL_AC: usize = 300;
const ID_LABEL_ON_BATTERY: usize = 301;
const ID_LABEL_CHARGE: usize = 302;
const ID_LABEL_RUNTIME: usize = 303;
const ID_LABEL_INPUT: usize = 304;
const ID_LABEL_OUTPUT: usize = 305;
const ID_LABEL_LOAD: usize = 306;
const ID_LABEL_UPDATED: usize = 307;
const ID_LABEL_THRESHOLD: usize = 308;
const ID_LABEL_DELAY: usize = 309;
const ID_LABEL_WARNING: usize = 310;
const ID_LABEL_MODE: usize = 311;
const ID_NOTE_CLOSE: usize = 312;
const ID_SHUTDOWN_NOW: usize = 2000;
const ID_CANCEL_SHUTDOWN: usize = 2001;

const MAIN_CONTROLS: &[usize] = &[
    ID_STATUS,
    ID_READ_STATE,
    ID_LABEL_AC,
    ID_AC,
    ID_LABEL_ON_BATTERY,
    ID_ON_BATTERY,
    ID_LABEL_CHARGE,
    ID_CHARGE,
    ID_LABEL_RUNTIME,
    ID_RUNTIME,
    ID_LABEL_INPUT,
    ID_INPUT,
    ID_LABEL_OUTPUT,
    ID_OUTPUT,
    ID_LABEL_LOAD,
    ID_LOAD,
    ID_LABEL_UPDATED,
    ID_UPDATED,
    ID_DEVICE,
    ID_SECTION,
    ID_AUTO,
    ID_LABEL_THRESHOLD,
    ID_THRESHOLD,
    ID_THRESHOLD_UNIT,
    ID_LABEL_DELAY,
    ID_DELAY,
    ID_LABEL_WARNING,
    ID_WARNING,
    ID_LABEL_MODE,
    ID_MODE,
    ID_START_WITH_WINDOWS,
    ID_START_MINIMIZED,
    ID_SAVE,
    ID_SHUTDOWN_NOW,
    ID_NOTE_CLOSE,
];

const SETTINGS_CONTROLS: &[usize] = &[
    ID_SETTINGS_HEADING,
    ID_UPDATE_SECTION,
    ID_UPDATE_AUTO,
    ID_UPDATE_CHECK,
    ID_UPDATE_STATUS,
    ID_DEBUG_SECTION,
    ID_DEBUG_LOGGING,
    ID_DEBUG_NOTE,
    ID_BACK,
];

const CLASS_MAIN: &str = "UpsMonitorMain";
const CLASS_DIALOG: &str = "UpsMonitorDialog";


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogResult {
    Ok,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Info,
    Warning,
    Error,
    Confirm,
    Danger,
}

impl DialogKind {
    fn is_confirm(self) -> bool {
        matches!(self, Self::Confirm | Self::Danger)
    }

    fn colors(self) -> (u32, u32) {
        match self {
            Self::Info | Self::Confirm => (0x00EB_6325, 0x00D8_4E1D),
            Self::Warning => (0x0000_8CEB, 0x0000_70C0),
            Self::Error | Self::Danger => (0x0026_26DC, 0x001C_1CB9),
        }
    }

    fn title_color(self) -> u32 {
        match self {
            Self::Info | Self::Confirm => 0x0060_3A1D,
            Self::Warning => 0x0000_8CEB,
            Self::Error | Self::Danger => 0x0000_00C0,
        }
    }
}

struct DialogState {
    kind: DialogKind,
    title: String,
    text: String,
    primary: String,
    result: DialogResult,
    title_font: HFONT,
    text_font: HFONT,
    button_font: HFONT,
}

impl DialogState {
    fn new(kind: DialogKind, title: &str, text: &str, primary: &str) -> Self {
        Self {
            kind,
            title: title.to_string(),
            text: text.to_string(),
            primary: primary.to_string(),
            result: if kind.is_confirm() {
                DialogResult::Cancel
            } else {
                DialogResult::Ok
            },
            title_font: make_font(-20, FW_SEMIBOLD),
            text_font: make_font(-15, FW_NORMAL),
            button_font: make_font(-15, FW_SEMIBOLD),
        }
    }
}

impl Drop for DialogState {
    fn drop(&mut self) {
        unsafe {
            for font in [self.title_font, self.text_font, self.button_font] {
                if !font.is_null() {
                    DeleteObject(font as HGDIOBJ);
                }
            }
        }
    }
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
    dialog_open: bool,
    exit_requested: bool,
    pending_notice: Option<String>,
    updates: UpdateHandle,
    update_busy: bool,
    update_status: String,
    last_update_check: Option<Instant>,
    show_settings: bool,
    menu_open: bool,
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
        let read_state = unsafe { GetDlgItem(self.hwnd, ID_READ_STATE as i32) };
        if !read_state.is_null() && !self.show_settings {
            unsafe {
                ShowWindow(
                    read_state,
                    if s.read_state == "OK" {
                        SW_HIDE
                    } else {
                        SW_SHOW
                    },
                );
            }
        }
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
        self.update_pending_controls();
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
            let status = GetDlgItem(self.hwnd, ID_STATUS as i32);
            if !status.is_null() {
                InvalidateRect(status, std::ptr::null(), 1);
            }
        }
    }

    fn drain_snapshots(&mut self) {
        let mut got_snapshot = false;
        let mut notice = None;
        while let Ok(mut snapshot) = self.rx.try_recv() {
            notice = snapshot.notice.take();
            self.snapshot = Some(snapshot);
            got_snapshot = true;
        }
        if got_snapshot {
            self.update_labels();
            let update = self.snapshot.as_ref().map(|s| {
                let mut tip = format!("UPS Monitor - {} ({})", s.tray.label(), s.read_state);
                if s.shutdown_pending {
                    tip.push_str(" - shutdown pending");
                }
                (s.tray, tip)
            });
            if let Some((tray, tip)) = update {
                if self.tray_state != Some(tray) || self.tray_tip != tip {
                    self.set_tray(tray, &tip);
                }
            }
        }
        if let Some(n) = notice {
            self.pending_notice = Some(n);
        }
        if !self.dialog_open {
            if let Some(n) = self.pending_notice.take() {
                self.shutting_down.store(false, Ordering::SeqCst);
                self.alert("UPS Monitor", &n, DialogKind::Warning);
            }
        }
    }

    fn update_pending_controls(&self) {
        let pending = !self.show_settings
            && self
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

    fn show_control(&self, id: usize, visible: bool) {
        unsafe {
            let child = GetDlgItem(self.hwnd, id as i32);
            if !child.is_null() {
                ShowWindow(child, if visible { SW_SHOW } else { SW_HIDE });
            }
        }
    }

    fn apply_view(&mut self) {
        let settings = self.show_settings;
        for &id in MAIN_CONTROLS {
            self.show_control(id, !settings);
        }
        for &id in SETTINGS_CONTROLS {
            self.show_control(id, settings);
        }
        self.show_control(ID_MENU_ITEM, false);
        self.menu_open = false;
        if settings {
            self.show_control(ID_CANCEL_SHUTDOWN, false);
            self.show_control(ID_PENDING, false);
        } else {
            self.update_pending_controls();
            self.update_labels();
        }
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn menu_button_clicked(&mut self) {
        self.menu_open = !self.menu_open;
        if self.menu_open {
            let label = if self.show_settings {
                "Back to Monitor"
            } else {
                "App Settings"
            };
            set_text(self.hwnd, ID_MENU_ITEM, label);
            self.show_control(ID_MENU_ITEM, true);
            unsafe {
                let child = GetDlgItem(self.hwnd, ID_MENU_ITEM as i32);
                if !child.is_null() {
                    InvalidateRect(child, std::ptr::null(), 1);
                }
            }
        } else {
            self.show_control(ID_MENU_ITEM, false);
        }
    }

    fn menu_item_clicked(&mut self) {
        self.show_settings = !self.show_settings;
        self.apply_view();
    }

    fn back_to_monitor(&mut self) {
        self.show_settings = false;
        self.apply_view();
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
        set_combo(
            self.hwnd,
            ID_MODE,
            if c.enable_shutdown && !c.dry_run { 1 } else { 0 },
        );
        set_check(self.hwnd, ID_START_WITH_WINDOWS, c.start_with_os);
        set_check(
            self.hwnd,
            ID_START_MINIMIZED,
            c.start_with_os && c.start_minimized,
        );
        set_check(self.hwnd, ID_UPDATE_AUTO, c.auto_check_updates);
        set_check(self.hwnd, ID_DEBUG_LOGGING, c.debug_logging);
        self.update_auto_controls();
        self.update_startup_controls();
    }

    fn read_form(&self) -> Result<Config, String> {
        let mut c = self.config.clone();
        if get_check(self.hwnd, ID_AUTO) {
            let threshold = get_text(self.hwnd, ID_THRESHOLD);
            c.shutdown_threshold_percent =
                Some(crate::config::parse_battery_threshold(&threshold)?);
        } else {
            c.shutdown_threshold_percent = None;
        }
        c.shutdown_delay_seconds =
            parse_seconds(&get_text(self.hwnd, ID_DELAY), "Delay", 86_400)?;
        c.shutdown_warning_seconds =
            parse_seconds(&get_text(self.hwnd, ID_WARNING), "Warning period", 3_600)?;
        let real = get_combo(self.hwnd, ID_MODE) == 1;
        c.dry_run = !real;
        c.enable_shutdown = real;
        c.start_with_os = get_check(self.hwnd, ID_START_WITH_WINDOWS);
        c.start_minimized = c.start_with_os && get_check(self.hwnd, ID_START_MINIMIZED);
        c.auto_check_updates = get_check(self.hwnd, ID_UPDATE_AUTO);
        c.debug_logging = get_check(self.hwnd, ID_DEBUG_LOGGING);
        c.validate()?;
        Ok(c)
    }

    fn update_auto_controls(&self) {
        let enabled = get_check(self.hwnd, ID_AUTO);
        if enabled {
            let threshold = get_text(self.hwnd, ID_THRESHOLD);
            if crate::config::parse_battery_threshold(&threshold).is_err() {
                set_text(self.hwnd, ID_THRESHOLD, "20");
            }
        }
        unsafe {
            for id in [
                ID_THRESHOLD,
                ID_THRESHOLD_UNIT,
                ID_DELAY,
                ID_WARNING,
                ID_MODE,
            ] {
                let child = GetDlgItem(self.hwnd, id as i32);
                if !child.is_null() {
                    EnableWindow(child, if enabled { 1 } else { 0 });
                    InvalidateRect(child, std::ptr::null(), 1);
                }
            }
        }
    }

    fn update_startup_controls(&self) {
        let enabled = get_check(self.hwnd, ID_START_WITH_WINDOWS);
        unsafe {
            let child = GetDlgItem(self.hwnd, ID_START_MINIMIZED as i32);
            if !child.is_null() {
                if !enabled {
                    set_check(self.hwnd, ID_START_MINIMIZED, false);
                }
                EnableWindow(child, if enabled { 1 } else { 0 });
                InvalidateRect(child, std::ptr::null(), 1);
            }
        }
    }

    fn save(&mut self) {
        let c = match self.read_form() {
            Ok(c) => c,
            Err(e) => {
                self.alert("Settings not saved", &e, DialogKind::Error);
                return;
            }
        };
        if c == self.config {
            self.load_form();
            self.alert(
                "Settings saved",
                "Your settings were saved.",
                DialogKind::Info,
            );
            return;
        }
        if c.shutdown_threshold_percent.is_some() && c.enable_shutdown && !c.dry_run {
            let level = c.shutdown_threshold_percent.unwrap_or(0);
            let message = format!(
                "Windows will shut down automatically when the battery charge is at or below {level}%.\n\nContinue?"
            );
            if !self.confirm(
                "Enable real shutdown?",
                &message,
                "Continue",
                DialogKind::Confirm,
            ) {
                return;
            }
        }
        if let Err(e) = Config::save(&self.config_path, &c) {
            self.alert(
                "Settings not saved",
                &format!("Cannot write {}: {e}", self.config_path.display()),
                DialogKind::Error,
            );
            return;
        }
        let startup_error = if c.start_with_os != self.config.start_with_os {
            crate::startup::set_enabled(c.start_with_os, &self.config_path).err()
        } else {
            None
        };
        let previous_auto_check = self.config.auto_check_updates;
        self.config = c.clone();
        if c.auto_check_updates && !previous_auto_check {
            self.last_update_check = None;
        }
        let _ = self.tx.send(Command::SaveConfig(c));
        self.load_form();
        if let Some(e) = startup_error {
            self.alert("Startup setting not changed", &e, DialogKind::Error);
        } else {
            self.alert(
                "Settings saved",
                "Your settings were saved.",
                DialogKind::Info,
            );
        }
    }

    fn request_shutdown(&mut self) {
        let pending = self
            .snapshot
            .as_ref()
            .map(|s| s.shutdown_pending)
            .unwrap_or(false);
        if pending || self.shutting_down.load(Ordering::SeqCst) {
            self.alert(
                "Shutdown pending",
                "A shutdown is already pending.",
                DialogKind::Warning,
            );
            return;
        }
        if self.confirm(
            "Shut down Windows now?",
            "Windows will shut down after the warning period.\n\nContinue?",
            "Shut down",
            DialogKind::Danger,
        ) {
            self.shutting_down.store(true, Ordering::SeqCst);
            let _ = self.tx.send(Command::ShutdownNow);
        }
    }

    fn show_dialog(
        &mut self,
        title: &str,
        text: &str,
        kind: DialogKind,
        primary: &str,
    ) -> DialogResult {
        if self.dialog_open {
            return DialogResult::Cancel;
        }
        self.dialog_open = true;
        let result = gui_dialog(self.hwnd, title, text, kind, primary);
        self.dialog_open = false;
        if self.exit_requested {
            self.exit_requested = false;
            unsafe {
                PostMessageW(self.hwnd, WM_COMMAND, ID_EXIT as WPARAM, 0);
            }
        }
        result
    }

    fn alert(&mut self, title: &str, text: &str, kind: DialogKind) {
        let _ = self.show_dialog(title, text, kind, "OK");
    }

    fn confirm(&mut self, title: &str, text: &str, primary: &str, kind: DialogKind) -> bool {
        self.show_dialog(title, text, kind, primary) == DialogResult::Ok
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

    fn set_update_button_enabled(&self, enabled: bool) {
        unsafe {
            let button = GetDlgItem(self.hwnd, ID_UPDATE_CHECK as i32);
            if !button.is_null() {
                EnableWindow(button, if enabled { 1 } else { 0 });
                InvalidateRect(button, std::ptr::null(), 1);
            }
        }
    }

    fn update_auto_checkbox_changed(&mut self) {
        let enabled = get_check(self.hwnd, ID_UPDATE_AUTO);
        if enabled == self.config.auto_check_updates {
            return;
        }
        let mut updated = self.config.clone();
        updated.auto_check_updates = enabled;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            set_check(self.hwnd, ID_UPDATE_AUTO, self.config.auto_check_updates);
            self.alert(
                "Update setting not saved",
                &format!("Cannot write {}: {e}", self.config_path.display()),
                DialogKind::Error,
            );
            return;
        }
        self.config.auto_check_updates = enabled;
        if enabled {
            self.last_update_check = None;
        }
        let _ = self.tx.send(Command::SaveConfig(updated));
    }

    fn debug_logging_changed(&mut self) {
        let enabled = get_check(self.hwnd, ID_DEBUG_LOGGING);
        if enabled == self.config.debug_logging {
            return;
        }
        let mut updated = self.config.clone();
        updated.debug_logging = enabled;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            set_check(self.hwnd, ID_DEBUG_LOGGING, self.config.debug_logging);
            self.alert(
                "Debug logging not saved",
                &format!("Cannot write {}: {e}", self.config_path.display()),
                DialogKind::Error,
            );
            return;
        }
        self.config = updated.clone();
        let _ = self.tx.send(Command::SaveConfig(updated));
    }

    fn start_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.update_status = "Checking for updates...".to_string();
        set_text(self.hwnd, ID_UPDATE_STATUS, &self.update_status);
        self.set_update_button_enabled(false);
        self.last_update_check = Some(Instant::now());
        self.updates.check();
    }

    fn request_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        let pending = self
            .snapshot
            .as_ref()
            .map(|s| s.shutdown_pending)
            .unwrap_or(false)
            || self.shutting_down.load(Ordering::SeqCst);
        if pending {
            self.alert(
                "Updates",
                "A shutdown is pending. Check for updates after you cancel it.",
                DialogKind::Warning,
            );
            return;
        }
        self.start_update_check();
    }

    fn maybe_auto_update_check(&mut self) {
        if !self.config.auto_check_updates || self.update_busy {
            return;
        }
        if let Some(last) = self.last_update_check {
            if last.elapsed() < crate::update::CHECK_INTERVAL {
                return;
            }
        }
        let pending = self
            .snapshot
            .as_ref()
            .map(|s| s.shutdown_pending)
            .unwrap_or(false)
            || self.shutting_down.load(Ordering::SeqCst);
        if pending {
            return;
        }
        self.start_update_check();
    }

    fn drain_update_events(&mut self) -> bool {
        let mut restart = false;
        while let Some(event) = self.updates.try_recv() {
            match event {
                UpdateEvent::UpToDate => {
                    self.update_busy = false;
                    self.update_status = "You are up to date.".to_string();
                    self.set_update_button_enabled(true);
                }
                UpdateEvent::UpdateAvailable(info) => {
                    self.update_status = format!(
                        "Version {} is available. Downloading update...",
                        info.version
                    );
                }
                UpdateEvent::Restarting(info) => {
                    self.update_status = format!(
                        "Update {} is ready. Restarting...",
                        info.version
                    );
                    restart = true;
                }
                UpdateEvent::Error(message) => {
                    self.update_busy = false;
                    self.update_status = format!("Update failed: {message}");
                    self.set_update_button_enabled(true);
                }
            }
            set_text(self.hwnd, ID_UPDATE_STATUS, &self.update_status);
        }
        restart
    }

    fn exit(&mut self) {
        let _ = self.tx.send(Command::Exit);
        if self.dialog_open {
            self.exit_requested = true;
            return;
        }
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
            dialog_open: false,
            exit_requested: false,
            pending_notice: None,
            updates: UpdateHandle::spawn(),
            update_busy: false,
            update_status: format!("Current version: {}", crate::update::CURRENT_VERSION),
            last_update_check: None,
            show_settings: false,
            menu_open: false,
        });

        let title = wide("UPS Monitor");
        let hwnd = CreateWindowExW(
            0,
            main_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            100,
            100,
            600,
            680,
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
        app.apply_view();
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
        app.maybe_auto_update_check();
        if !app.config.start_minimized || !app.config.start_with_os {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }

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
    let number_edit =
        WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32;
    let check = WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX as u32;
    let button = WS_CHILD | WS_VISIBLE | BS_OWNERDRAW as u32;
    let hidden_button = WS_CHILD | BS_OWNERDRAW as u32;
    let hidden_label = WS_CHILD | SS_LEFT;
    let combo =
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | (CBS_DROPDOWNLIST as u32) | WS_VSCROLL;

    add_control(
        hwnd,
        hinstance,
        fonts.status,
        ID_STATUS,
        "STATIC",
        "Waiting for the first reading...",
        label,
        48,
        64,
        480,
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
        92,
        480,
        18,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_AC,
        "STATIC",
        "AC present",
        label,
        24,
        132,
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
        140,
        130,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_ON_BATTERY,
        "STATIC",
        "On battery",
        label,
        310,
        132,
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
        426,
        130,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_CHARGE,
        "STATIC",
        "Charge",
        label,
        24,
        162,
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
        140,
        160,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_RUNTIME,
        "STATIC",
        "Runtime",
        label,
        310,
        162,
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
        426,
        160,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_INPUT,
        "STATIC",
        "Input",
        label,
        24,
        192,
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
        140,
        190,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_OUTPUT,
        "STATIC",
        "Output",
        label,
        310,
        192,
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
        426,
        190,
        150,
        24,
    );

    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_LOAD,
        "STATIC",
        "Load",
        label,
        24,
        222,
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
        140,
        220,
        160,
        24,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_UPDATED,
        "STATIC",
        "Updated",
        label,
        310,
        222,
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
        426,
        220,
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
        254,
        552,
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
        292,
        300,
        22,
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
        320,
        300,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_THRESHOLD,
        "STATIC",
        "Shut down when at or below",
        label,
        24,
        350,
        200,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_THRESHOLD,
        "EDIT",
        "off",
        number_edit,
        230,
        346,
        70,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_THRESHOLD_UNIT,
        "STATIC",
        "%",
        label,
        304,
        350,
        24,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_DELAY,
        "STATIC",
        "Delay after level (seconds)",
        label,
        24,
        380,
        200,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DELAY,
        "EDIT",
        "0",
        number_edit,
        230,
        376,
        70,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_WARNING,
        "STATIC",
        "Warning (seconds)",
        label,
        24,
        410,
        200,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_WARNING,
        "EDIT",
        "30",
        number_edit,
        230,
        406,
        70,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_LABEL_MODE,
        "STATIC",
        "Action at this level",
        label,
        24,
        440,
        200,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_MODE,
        "COMBOBOX",
        "",
        combo,
        230,
        436,
        220,
        200,
    );
    let mode = GetDlgItem(hwnd, ID_MODE as i32);
    if !mode.is_null() {
        SendMessageW(
            mode,
            CB_ADDSTRING,
            0,
            wide("Log only (no shutdown)").as_ptr() as LPARAM,
        );
        SendMessageW(
            mode,
            CB_ADDSTRING,
            0,
            wide("Real shutdown").as_ptr() as LPARAM,
        );
    }
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_START_WITH_WINDOWS,
        "BUTTON",
        "Start with Windows",
        check,
        24,
        474,
        190,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_START_MINIMIZED,
        "BUTTON",
        "Start minimized to tray",
        check,
        230,
        474,
        220,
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
        520,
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
        520,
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
        520,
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
        562,
        552,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.subtitle,
        ID_NOTE_CLOSE,
        "STATIC",
        "Close hides this window. The tray icon stays.",
        label,
        24,
        590,
        552,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.status,
        ID_SETTINGS_HEADING,
        "STATIC",
        "App Settings",
        label,
        24,
        138,
        400,
        26,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_UPDATE_SECTION,
        "STATIC",
        "Updates",
        label,
        24,
        186,
        320,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_UPDATE_AUTO,
        "BUTTON",
        "Automatically Check For Updates",
        check,
        24,
        220,
        330,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_UPDATE_CHECK,
        "BUTTON",
        "Check For Updates",
        button,
        406,
        212,
        170,
        34,
    );
    let version_text = format!("Current version: {}", crate::update::CURRENT_VERSION);
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_UPDATE_STATUS,
        "STATIC",
        &version_text,
        label,
        24,
        252,
        552,
        40,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.value,
        ID_DEBUG_SECTION,
        "STATIC",
        "Debug",
        label,
        24,
        324,
        320,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DEBUG_LOGGING,
        "BUTTON",
        "Debug Logging",
        check,
        24,
        356,
        330,
        22,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DEBUG_NOTE,
        "STATIC",
        "When off, no log or status files are written while the app runs.",
        label,
        24,
        382,
        552,
        20,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_BACK,
        "BUTTON",
        "Back to Monitor",
        button,
        24,
        430,
        170,
        34,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_MENU,
        "BUTTON",
        "",
        button,
        20,
        10,
        34,
        30,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.button,
        ID_MENU_ITEM,
        "BUTTON",
        "App Settings",
        hidden_button,
        20,
        46,
        170,
        32,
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
                left: 66,
                top: 10,
                right: rect.right - 24,
                bottom: 40,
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
                left: 66,
                top: 40,
                right: rect.right - 24,
                bottom: 58,
            };
            let subtitle = app
                .snapshot
                .as_ref()
                .map(|s| s.reading.device.product.as_str())
                .unwrap_or("USB HID UPS");
            DrawTextW(
                hdc,
                wide(subtitle).as_ptr(),
                -1,
                &mut r,
                DT_LEFT | DT_SINGLELINE,
            );
            SelectObject(hdc, old);

            let color = app.tray_state.map(tray_color).unwrap_or(0x0000_00C0);
            let brush = CreateSolidBrush(color);
            let pen = CreatePen(PS_SOLID as i32, 1, color);
            let old_brush = SelectObject(hdc, brush as HGDIOBJ);
            let old_pen = SelectObject(hdc, pen as HGDIOBJ);
            Ellipse(hdc, 24, 72, 36, 84);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(brush as HGDIOBJ);
            DeleteObject(pen as HGDIOBJ);

            let pen = CreatePen(PS_SOLID as i32, 1, 0x00E0_E0E0);
            let old_pen = SelectObject(hdc, pen as HGDIOBJ);
            let separators: &[i32] = if app.show_settings {
                &[118, 304]
            } else {
                &[118, 280, 506]
            };
            for &y in separators {
                MoveToEx(hdc, 24, y, std::ptr::null_mut());
                LineTo(hdc, rect.right - 24, y);
            }
            SelectObject(hdc, old_pen);
            DeleteObject(pen as HGDIOBJ);

            EndPaint(hwnd, &ps);
            0
        }
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            let id = GetDlgCtrlID(lparam as HWND);
            let color = if IsWindowEnabled(lparam as HWND) == 0 {
                0x0080_8080
            } else if id == ID_PENDING as i32 {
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
                || id == ID_UPDATE_SECTION as i32
                || id == ID_DEBUG_SECTION as i32
                || id == ID_SETTINGS_HEADING as i32
                || id == ID_MODE as i32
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
            let color = if IsWindowEnabled(lparam as HWND) == 0 {
                0x0080_8080
            } else {
                0x0020_2020
            };
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, color);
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
            if id == ID_MENU {
                return draw_hamburger(dis);
            }
            let menu_label = if app.show_settings {
                "Back to Monitor"
            } else {
                "App Settings"
            };
            let (normal, pressed, text_color, label) = match id {
                ID_SAVE => (0x00EB_6325, 0x00D8_4E1D, 0x00FF_FFFF, "Save settings"),
                ID_SHUTDOWN_NOW => (0x0026_26DC, 0x001C_1CB9, 0x00FF_FFFF, "Shut down now"),
                ID_CANCEL_SHUTDOWN => (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, "Cancel shutdown"),
                ID_UPDATE_CHECK => (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, "Check For Updates"),
                ID_BACK => (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, "Back to Monitor"),
                ID_MENU_ITEM => (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, menu_label),
                _ => return 0,
            };
            draw_button(dis, app.fonts.button, normal, pressed, text_color, label)
        }
        WM_SNAPSHOT => {
            app.drain_snapshots();
            if app.drain_update_events() {
                app.exit();
                return 0;
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_ID {
                app.drain_snapshots();
                if app.drain_update_events() {
                    app.exit();
                    return 0;
                }
                app.maybe_auto_update_check();
            }
            0
        }
        WM_SHUTDOWN_DONE => {
            app.shutting_down.store(false, Ordering::SeqCst);
            app.pending_notice = Some(
                "The shutdown request was sent. Windows will shut down after the warning period.\n\nTo cancel it, click Cancel shutdown."
                    .to_string(),
            );
            if !app.dialog_open {
                if let Some(n) = app.pending_notice.take() {
                    app.alert("UPS Monitor", &n, DialogKind::Warning);
                }
            }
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
                ID_MENU => app.menu_button_clicked(),
                ID_MENU_ITEM => app.menu_item_clicked(),
                ID_BACK => app.back_to_monitor(),
                ID_SAVE => app.save(),
                ID_AUTO => app.update_auto_controls(),
                ID_START_WITH_WINDOWS => app.update_startup_controls(),
                ID_UPDATE_AUTO => app.update_auto_checkbox_changed(),
                ID_DEBUG_LOGGING => app.debug_logging_changed(),
                ID_SHUTDOWN_NOW => app.request_shutdown(),
                ID_CANCEL_SHUTDOWN => app.cancel_shutdown(),
                ID_UPDATE_CHECK => app.request_update_check(),
                _ => {}
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn draw_button(
    dis: &DRAWITEMSTRUCT,
    font: HFONT,
    normal: u32,
    pressed: u32,
    text_color: u32,
    label: &str,
) -> LRESULT {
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
    let old_font = SelectObject(dis.hDC, font as HGDIOBJ);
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

fn draw_hamburger(dis: &DRAWITEMSTRUCT) -> LRESULT {
    let disabled = dis.itemState & ODS_DISABLED != 0;
    let selected = dis.itemState & ODS_SELECTED != 0;
    let bg = if disabled {
        0x00F6_F4F3
    } else if selected {
        0x00DB_D5D1
    } else {
        0x00EB_E7E5
    };
    let fg = if disabled { 0x00AF_A39C } else { 0x0027_1811 };
    unsafe {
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
        let line_pen = CreatePen(PS_SOLID as i32, 2, fg);
        let old_line = SelectObject(dis.hDC, line_pen as HGDIOBJ);
        let left = dis.rcItem.left + 9;
        let right = dis.rcItem.right - 9;
        let center_y = (dis.rcItem.top + dis.rcItem.bottom) / 2;
        for offset in [-5, 0, 5] {
            MoveToEx(dis.hDC, left, center_y + offset, std::ptr::null_mut());
            LineTo(dis.hDC, right, center_y + offset);
        }
        SelectObject(dis.hDC, old_line);
        DeleteObject(line_pen as HGDIOBJ);
        SelectObject(dis.hDC, old_brush);
        SelectObject(dis.hDC, old_pen);
        DeleteObject(brush as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);
    }
    1
}

fn gui_dialog(
    parent: HWND,
    title: &str,
    text: &str,
    kind: DialogKind,
    primary: &str,
) -> DialogResult {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS_DIALOG);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(dialog_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        let _ = RegisterClassW(&wc);

        let mut state = Box::new(DialogState::new(kind, title, text, primary));
        let width = 460;
        let estimated_lines = text
            .lines()
            .map(|line| ((line.len() as i32 + 44) / 45).max(1))
            .sum::<i32>()
            .clamp(2, 8);
        let height = 155 + estimated_lines * 20;
        let (x, y) = center_on_parent(parent, width, height);
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide("UPS Monitor").as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            width,
            height,
            parent,
            std::ptr::null_mut(),
            hinstance,
            &mut *state as *mut DialogState as *const c_void,
        );
        if hwnd.is_null() {
            return if kind.is_confirm() {
                DialogResult::Cancel
            } else {
                DialogResult::Ok
            };
        }

        create_dialog_buttons(hwnd, hinstance, &state);
        let icon = SendMessageW(parent, WM_GETICON, ICON_SMALL as WPARAM, 0);
        if icon != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon);
        }
        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetFocus(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
        state.result
    }
}

unsafe fn create_dialog_buttons(hwnd: HWND, hinstance: *mut c_void, state: &DialogState) {
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    let primary_w = 130;
    let primary_h = 34;
    let primary_x = client.right - 22 - primary_w;
    let primary_y = client.bottom - 18 - primary_h;
    let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32;
    add_control(
        hwnd,
        hinstance,
        state.button_font,
        IDOK as usize,
        "BUTTON",
        &state.primary,
        style,
        primary_x,
        primary_y,
        primary_w,
        primary_h,
    );
    if state.kind.is_confirm() {
        let secondary_w = 110;
        add_control(
            hwnd,
            hinstance,
            state.button_font,
            IDCANCEL as usize,
            "BUTTON",
            "Cancel",
            style,
            primary_x - 10 - secondary_w,
            primary_y,
            secondary_w,
            primary_h,
        );
    }
}

unsafe extern "system" fn dialog_proc(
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

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect);
            let white = CreateSolidBrush(0x00FF_FFFF);
            FillRect(hdc, &rect, white);
            DeleteObject(white as HGDIOBJ);

            let bar = CreateSolidBrush(state.kind.title_color());
            let bar_rect = RECT {
                left: 0,
                top: 0,
                right: 5,
                bottom: rect.bottom,
            };
            FillRect(hdc, &bar_rect, bar);
            DeleteObject(bar as HGDIOBJ);

            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, state.kind.title_color());
            let old = SelectObject(hdc, state.title_font as HGDIOBJ);
            let mut r = RECT {
                left: 22,
                top: 16,
                right: rect.right - 22,
                bottom: 48,
            };
            DrawTextW(
                hdc,
                wide(&state.title).as_ptr(),
                -1,
                &mut r,
                DT_LEFT | DT_SINGLELINE,
            );
            SelectObject(hdc, old);

            SetTextColor(hdc, 0x0030_3030);
            let old = SelectObject(hdc, state.text_font as HGDIOBJ);
            let mut r = RECT {
                left: 22,
                top: 54,
                right: rect.right - 22,
                bottom: rect.bottom - 64,
            };
            DrawTextW(
                hdc,
                wide(&state.text).as_ptr(),
                -1,
                &mut r,
                DT_LEFT | DT_WORDBREAK,
            );
            SelectObject(hdc, old);

            EndPaint(hwnd, &ps);
            0
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            let (normal, pressed, text_color, label) = if dis.CtlID == IDOK as u32 {
                let (normal, pressed) = state.kind.colors();
                (normal, pressed, 0x00FF_FFFF, state.primary.as_str())
            } else {
                (0x00EB_E7E5, 0x00DB_D5D1, 0x0027_1811, "Cancel")
            };
            draw_button(dis, state.button_font, normal, pressed, text_color, label)
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            match id {
                x if x == IDOK as usize => {
                    state.result = DialogResult::Ok;
                    DestroyWindow(hwnd);
                }
                x if x == IDCANCEL as usize => {
                    state.result = DialogResult::Cancel;
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            state.result = if state.kind.is_confirm() {
                DialogResult::Cancel
            } else {
                DialogResult::Ok
            };
            DestroyWindow(hwnd);
            0
        }
        WM_KEYDOWN => {
            let key = wparam as u16;
            if key == VK_RETURN {
                state.result = DialogResult::Ok;
                DestroyWindow(hwnd);
            } else if key == VK_ESCAPE {
                state.result = if state.kind.is_confirm() {
                    DialogResult::Cancel
                } else {
                    DialogResult::Ok
                };
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn center_on_parent(parent: HWND, width: i32, height: i32) -> (i32, i32) {
    let mut rect: RECT = std::mem::zeroed();
    let visible = !parent.is_null()
        && IsWindowVisible(parent) != 0
        && IsIconic(parent) == 0
        && GetWindowRect(parent, &mut rect) != 0;
    if visible {
        let x = rect.left + ((rect.right - rect.left) - width) / 2;
        let y = rect.top + ((rect.bottom - rect.top) - height) / 2;
        return (x.max(0), y.max(0));
    }
    let screen_w = GetSystemMetrics(SM_CXSCREEN);
    let screen_h = GetSystemMetrics(SM_CYSCREEN);
    (
        ((screen_w - width) / 2).max(0),
        ((screen_h - height) / 2).max(0),
    )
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
        let brush = CreateSolidBrush(tray_color(state));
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

fn set_combo(hwnd: HWND, id: usize, index: i32) {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if !child.is_null() {
            SendMessageW(child, CB_SETCURSEL, index as WPARAM, 0);
        }
    }
}

fn get_combo(hwnd: HWND, id: usize) -> i32 {
    unsafe {
        let child = GetDlgItem(hwnd, id as i32);
        if child.is_null() {
            return 0;
        }
        SendMessageW(child, CB_GETCURSEL, 0, 0) as i32
    }
}

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Show a startup error in a message box. The GUI has no console, so this is
/// the last-resort error path before the window exists.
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

/// Bring the existing GUI window to the front when a second copy starts.
pub fn activate_existing() {
    unsafe {
        let hwnd = FindWindowW(wide(CLASS_MAIN).as_ptr(), std::ptr::null());
        if hwnd.is_null() {
            return;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }
}

/// Wake the GUI thread to read a new snapshot.
pub fn post_snapshot_ready() {
    let hwnd = MAIN_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_SNAPSHOT, 0, 0);
        }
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
        assert_eq!(tray_color(TrayState::NotConnected), 0x0000_00E0);
        assert_eq!(tray_color(TrayState::AutoOff), 0x0000_D8E8);
        assert_eq!(tray_color(TrayState::Good), 0x0020_B020);
    }

    #[test]
    fn tray_state_follows_connection_and_auto_shutdown() {
        use crate::ui::tray_state;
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
        c.start_with_os = true;
        c.start_minimized = true;
        Config::save(&path, &c).unwrap();
        let loaded = Config::from_file(&path).unwrap();
        assert_eq!(loaded, c);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
