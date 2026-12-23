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
    BeginPaint, BitBlt, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FillRect, GetDC, InvalidateRect, LineTo, MoveToEx, ReleaseDC, RoundRect,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, UpdateWindow, BI_BITFIELDS, BITMAPINFO,
    BITMAPV5HEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    FF_DONTCARE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HGDIOBJ, HFONT, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, DrawIconEx, FindWindowW, GetClientRect,
    GetCursorPos,
    GetDlgCtrlID, GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, IsDialogMessageW, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW,
    MessageBoxW, MINMAXINFO, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TrackPopupMenu, TranslateMessage, BS_OWNERDRAW, CREATESTRUCTW, ES_AUTOHSCROLL, ES_NUMBER,
    GWLP_USERDATA, ICONINFO, DI_NORMAL, ICON_BIG, ICON_SMALL, IDC_ARROW, IDCANCEL, IDOK,
    MB_ICONERROR, MB_ICONEXCLAMATION, MB_OK, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, SW_RESTORE, SW_SHOW,
    TPM_BOTTOMALIGN,
    TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_DRAWITEM, WM_ERASEBKGND, WM_GETICON, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WM_SETICON, WM_SETTINGCHANGE,
    WM_SHOWWINDOW, WM_SIZE, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT,
    WS_EX_DLGMODALFRAME, WS_MINIMIZEBOX, SM_CXSCREEN, SM_CYSCREEN, WS_OVERLAPPED, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE,
};

use crate::config::{AppTheme, Config};
use crate::theme::{Rgb, ThemeColors};
use crate::ui::{Command, Snapshot, TrayState};
use crate::update::{UpdateEvent, UpdateHandle};

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHUTDOWN_DONE: u32 = WM_APP + 3;
const WM_SNAPSHOT: u32 = WM_APP + 4;
const WM_ON_BATTERY: u32 = WM_APP + 5;
const TIMER_ID: usize = 1;
/// Snapshots and update events wake the window with messages. The timer
/// runs the daily update check, so 60 s is enough and keeps idle wakeups low.
const UPDATE_CHECK_TIMER_MS: u32 = 60_000;
const TRAY_ID: u32 = 1;

const ID_OPEN: usize = 1001;
const ID_EXIT: usize = 1002;
const ID_CHECK_UPDATES: usize = 1003;

const ID_AUTO: usize = 110;
const ID_THRESHOLD: usize = 111;
const ID_DELAY: usize = 112;
const ID_WARNING: usize = 113;
const ID_SAVE: usize = 116;
const ID_START_WITH_WINDOWS: usize = 122;
const ID_START_MINIMIZED: usize = 123;
const ID_UPDATE_AUTO: usize = 125;
const ID_UPDATE_CHECK: usize = 126;
const ID_DEBUG_LOGGING: usize = 130;
const ID_NOTIFY_ON_BATTERY: usize = 131;
const ID_MENU: usize = 132;
const ID_MENU_ITEM: usize = 133;
const ID_BACK: usize = 135;
const ID_MODE_LOG: usize = 140;
const ID_MODE_REAL: usize = 141;
const ID_THEME_LIGHT: usize = 142;
const ID_THEME_DARK: usize = 143;
const ID_THEME_SYSTEM: usize = 144;
const ID_SHUTDOWN_NOW: usize = 2000;
const ID_CANCEL_SHUTDOWN: usize = 2001;

const MAIN_CONTROLS: &[usize] = &[
    ID_AUTO,
    ID_THRESHOLD,
    ID_DELAY,
    ID_WARNING,
    ID_MODE_LOG,
    ID_MODE_REAL,
    ID_START_WITH_WINDOWS,
    ID_START_MINIMIZED,
    ID_SAVE,
    ID_SHUTDOWN_NOW,
    ID_CANCEL_SHUTDOWN,
];

const SETTINGS_CONTROLS: &[usize] = &[
    ID_THEME_LIGHT,
    ID_THEME_DARK,
    ID_THEME_SYSTEM,
    ID_UPDATE_AUTO,
    ID_UPDATE_CHECK,
    ID_NOTIFY_ON_BATTERY,
    ID_DEBUG_LOGGING,
    ID_BACK,
];

const ALL_CONTROLS: &[usize] = &[
    ID_MENU,
    ID_MENU_ITEM,
    ID_AUTO,
    ID_THRESHOLD,
    ID_DELAY,
    ID_WARNING,
    ID_MODE_LOG,
    ID_MODE_REAL,
    ID_START_WITH_WINDOWS,
    ID_START_MINIMIZED,
    ID_SAVE,
    ID_SHUTDOWN_NOW,
    ID_CANCEL_SHUTDOWN,
    ID_THEME_LIGHT,
    ID_THEME_DARK,
    ID_THEME_SYSTEM,
    ID_UPDATE_AUTO,
    ID_UPDATE_CHECK,
    ID_NOTIFY_ON_BATTERY,
    ID_DEBUG_LOGGING,
    ID_BACK,
];

const CLASS_MAIN: &str = "UpsMonitorMain";
const CLASS_DIALOG: &str = "UpsMonitorDialog";

const MARGIN_X: i32 = 20;
const MIN_CLIENT_WIDTH: i32 = 584;
const WINDOW_WIDTH: i32 = 680;
const WINDOW_HEIGHT: i32 = 780;
const MIN_TRACK_WIDTH: i32 = 640;
const MIN_TRACK_HEIGHT: i32 = 720;

#[derive(Clone, Copy, Debug)]
struct Bounds {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Bounds {
    const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    fn right(self) -> i32 {
        self.x + self.w
    }

    fn bottom(self) -> i32 {
        self.y + self.h
    }

    fn inset(self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2 * dx).max(0),
            h: (self.h - 2 * dy).max(0),
        }
    }

    fn rect(self) -> RECT {
        RECT {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

#[derive(Clone, Copy)]
struct MonitorLayout {
    status: Bounds,
    metrics: [Bounds; 3],
    details: Bounds,
    shutdown: Bounds,
    fields: [Bounds; 3],
    mode_log: Bounds,
    mode_real: Bounds,
    start_os: Bounds,
    start_minimized: Bounds,
    save: Bounds,
    shutdown_now: Bounds,
    cancel_shutdown: Bounds,
}

fn monitor_layout(client_width: i32) -> MonitorLayout {
    let width = (client_width - 2 * MARGIN_X).max(MIN_CLIENT_WIDTH);
    let card_x = MARGIN_X;
    let content_w = width;
    let status = Bounds::new(card_x, 72, content_w, 84);
    let gap = 10;
    let metric_w = (content_w - 2 * gap) / 3;
    let metrics = [
        Bounds::new(card_x, 166, metric_w, 78),
        Bounds::new(card_x + metric_w + gap, 166, metric_w, 78),
        Bounds::new(card_x + 2 * (metric_w + gap), 166, metric_w, 78),
    ];
    let details = Bounds::new(card_x, 254, content_w, 124);
    let shutdown = Bounds::new(card_x, 388, content_w, 252);
    let inner_x = shutdown.x + 16;
    let inner_w = shutdown.w - 32;
    let field_gap = 12;
    let field_w = (inner_w - 2 * field_gap) / 3;
    let fields = [
        Bounds::new(inner_x, shutdown.y + 79, field_w, 26),
        Bounds::new(inner_x + field_w + field_gap, shutdown.y + 79, field_w, 26),
        Bounds::new(
            inner_x + 2 * (field_w + field_gap),
            shutdown.y + 79,
            field_w,
            26,
        ),
    ];
    let mode_real = Bounds::new(shutdown.right() - 16 - 132, shutdown.y + 108, 132, 32);
    let mode_log = Bounds::new(mode_real.x - 8 - 198, shutdown.y + 108, 198, 32);
    let startup_w = (inner_w - 12) / 2;
    let start_os = Bounds::new(inner_x, shutdown.y + 156, startup_w, 26);
    let start_minimized = Bounds::new(
        inner_x + startup_w + 12,
        shutdown.y + 156,
        inner_w - startup_w - 12,
        26,
    );
    let save = Bounds::new(inner_x, shutdown.y + 210, 140, 32);
    let shutdown_now = Bounds::new(shutdown.right() - 16 - 140, shutdown.y + 210, 140, 32);
    let cancel_shutdown = Bounds::new(
        shutdown.right() - 16 - 160,
        shutdown.y + 210,
        160,
        32,
    );
    MonitorLayout {
        status,
        metrics,
        details,
        shutdown,
        fields,
        mode_log,
        mode_real,
        start_os,
        start_minimized,
        save,
        shutdown_now,
        cancel_shutdown,
    }
}

#[derive(Clone, Copy)]
struct SettingsLayout {
    heading: Bounds,
    appearance: Bounds,
    theme_buttons: [Bounds; 3],
    notifications: Bounds,
    notify_on_battery: Bounds,
    updates: Bounds,
    update_auto: Bounds,
    update_check: Bounds,
    debug: Bounds,
    debug_logging: Bounds,
    back: Bounds,
}

fn settings_layout(client_width: i32) -> SettingsLayout {
    let width = (client_width - 2 * MARGIN_X).max(MIN_CLIENT_WIDTH);
    let card_x = MARGIN_X;
    let heading = Bounds::new(24, 80, width, 30);
    let appearance = Bounds::new(card_x, 118, width, 124);
    let theme_gap = 10;
    let theme_w = (width - 36 - 2 * theme_gap) / 3;
    let theme_y = appearance.y + 54;
    let theme_buttons = [
        Bounds::new(card_x + 18, theme_y, theme_w, 34),
        Bounds::new(
            card_x + 18 + theme_w + theme_gap,
            theme_y,
            theme_w,
            34,
        ),
        Bounds::new(
            card_x + 18 + 2 * (theme_w + theme_gap),
            theme_y,
            width - 36 - 2 * theme_w - 2 * theme_gap,
            34,
        ),
    ];
    let notifications = Bounds::new(card_x, 252, width, 100);
    let notify_on_battery = Bounds::new(card_x + 18, notifications.y + 34, width - 36, 26);
    let updates = Bounds::new(card_x, 362, width, 136);
    let update_auto = Bounds::new(card_x + 18, updates.y + 34, width - 36, 26);
    let update_check = Bounds::new(card_x + 18, updates.y + 68, 180, 32);
    let debug = Bounds::new(card_x, 508, width, 104);
    let debug_logging = Bounds::new(card_x + 18, debug.y + 34, width - 36, 26);
    let back = Bounds::new(card_x, 622, 170, 32);
    SettingsLayout {
        heading,
        appearance,
        theme_buttons,
        notifications,
        notify_on_battery,
        updates,
        update_auto,
        update_check,
        debug,
        debug_logging,
        back,
    }
}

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

    fn title_color(self, p: &ThemeColors) -> Rgb {
        match self {
            Self::Info | Self::Confirm => p.accent,
            Self::Warning => p.warning,
            Self::Error | Self::Danger => p.danger,
        }
    }

    fn primary_colors(self, p: &ThemeColors) -> (Rgb, Rgb, Rgb) {
        match self {
            Self::Info | Self::Confirm | Self::Warning => (p.accent, p.accent_pressed, p.on_accent),
            Self::Error | Self::Danger => (p.danger_bg, p.danger_bg_pressed, p.on_danger),
        }
    }
}

struct DialogState {
    kind: DialogKind,
    title: String,
    text: String,
    primary: String,
    result: DialogResult,
    dark: bool,
    title_font: HFONT,
    text_font: HFONT,
    button_font: HFONT,
}

impl DialogState {
    fn new(kind: DialogKind, title: &str, text: &str, primary: &str, dark: bool) -> Self {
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
            dark,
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
    section: HFONT,
    metric: HFONT,
    small: HFONT,
    page: HFONT,
}

impl Fonts {
    fn new() -> Self {
        Self {
            title: make_font(-26, FW_SEMIBOLD),
            subtitle: make_font(-13, FW_NORMAL),
            label: make_font(-14, FW_NORMAL),
            value: make_font(-15, FW_SEMIBOLD),
            status: make_font(-23, FW_BOLD),
            button: make_font(-15, FW_SEMIBOLD),
            section: make_font(-16, FW_SEMIBOLD),
            metric: make_font(-26, FW_SEMIBOLD),
            small: make_font(-12, FW_NORMAL),
            page: make_font(-23, FW_SEMIBOLD),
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
                self.section,
                self.metric,
                self.small,
                self.page,
            ] {
                if !font.is_null() {
                    DeleteObject(font as HGDIOBJ);
                }
            }
        }
    }
}

struct Brushes {
    field: HBRUSH,
    disabled_field: HBRUSH,
}

impl Brushes {
    fn new(dark: bool) -> Self {
        let p = ThemeColors::for_dark(dark);
        unsafe {
            Self {
                field: CreateSolidBrush(colorref(p.field_bg)),
                disabled_field: CreateSolidBrush(colorref(p.disabled_bg)),
            }
        }
    }

    fn refresh(&mut self, dark: bool) {
        unsafe {
            for brush in [self.field, self.disabled_field] {
                if !brush.is_null() {
                    DeleteObject(brush as HGDIOBJ);
                }
            }
        }
        *self = Self::new(dark);
    }
}

impl Drop for Brushes {
    fn drop(&mut self) {
        unsafe {
            for brush in [self.field, self.disabled_field] {
                if !brush.is_null() {
                    DeleteObject(brush as HGDIOBJ);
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

fn colorref(color: Rgb) -> u32 {
    color.0 as u32 | ((color.1 as u32) << 8) | ((color.2 as u32) << 16)
}

struct Canvas {
    hdc: HDC,
    p: ThemeColors,
}

impl Canvas {
    fn new(hdc: HDC, p: ThemeColors) -> Self {
        Self { hdc, p }
    }

    fn fill(&self, bounds: Bounds, color: Rgb) {
        unsafe {
            let brush = CreateSolidBrush(colorref(color));
            let mut rect = bounds.rect();
            FillRect(self.hdc, &mut rect, brush);
            DeleteObject(brush as HGDIOBJ);
        }
    }

    fn round(&self, bounds: Bounds, radius: i32, fill: Rgb, border: Rgb, border_width: i32) {
        unsafe {
            let brush = CreateSolidBrush(colorref(fill));
            let pen = CreatePen(PS_SOLID as i32, border_width.max(1), colorref(border));
            let old_brush = SelectObject(self.hdc, brush as HGDIOBJ);
            let old_pen = SelectObject(self.hdc, pen as HGDIOBJ);
            RoundRect(
                self.hdc,
                bounds.x,
                bounds.y,
                bounds.right(),
                bounds.bottom(),
                radius * 2,
                radius * 2,
            );
            SelectObject(self.hdc, old_brush);
            SelectObject(self.hdc, old_pen);
            DeleteObject(brush as HGDIOBJ);
            DeleteObject(pen as HGDIOBJ);
        }
    }

    fn line(&self, x1: i32, y1: i32, x2: i32, y2: i32, color: Rgb) {
        unsafe {
            let pen = CreatePen(PS_SOLID as i32, 1, colorref(color));
            let old = SelectObject(self.hdc, pen as HGDIOBJ);
            MoveToEx(self.hdc, x1, y1, std::ptr::null_mut());
            LineTo(self.hdc, x2, y2);
            SelectObject(self.hdc, old);
            DeleteObject(pen as HGDIOBJ);
        }
    }

    fn ellipse(&self, bounds: Bounds, color: Rgb) {
        unsafe {
            let brush = CreateSolidBrush(colorref(color));
            let pen = CreateSolidBrush(colorref(color));
            let old_brush = SelectObject(self.hdc, brush as HGDIOBJ);
            let old_pen = SelectObject(self.hdc, pen as HGDIOBJ);
            Ellipse(
                self.hdc,
                bounds.x,
                bounds.y,
                bounds.right(),
                bounds.bottom(),
            );
            SelectObject(self.hdc, old_brush);
            SelectObject(self.hdc, old_pen);
            DeleteObject(brush as HGDIOBJ);
            DeleteObject(pen as HGDIOBJ);
        }
    }

    fn text(&self, text: &str, bounds: Bounds, font: HFONT, color: Rgb, flags: u32) {
        unsafe {
            SetBkMode(self.hdc, TRANSPARENT as i32);
            SetTextColor(self.hdc, colorref(color));
            let old_font = SelectObject(self.hdc, font as HGDIOBJ);
            let mut rect = bounds.rect();
            DrawTextW(
                self.hdc,
                wide(text).as_ptr(),
                -1,
                &mut rect,
                flags,
            );
            SelectObject(self.hdc, old_font);
        }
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
    brushes: Brushes,
    dark: bool,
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
    auto_shutdown: bool,
    real_shutdown: bool,
    start_with_os: bool,
    start_minimized: bool,
    auto_check_updates: bool,
    notify_when_on_battery: bool,
    debug_logging: bool,
}

fn system_prefers_dark() -> bool {
    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("AppsUseLightTheme");
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut value as *mut u32 as *mut c_void,
            &mut size,
        );
        status == 0 && value == 0
    }
}

type DwmSetWindowAttributeFn =
    unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;

fn dwm_set_dark(hwnd: HWND, dark: bool) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    unsafe {
        let module = LoadLibraryW(wide("dwmapi.dll").as_ptr());
        if module.is_null() {
            return;
        }
        let Some(proc) = GetProcAddress(module, b"DwmSetWindowAttribute\0".as_ptr()) else {
            return;
        };
        let set_attribute: DwmSetWindowAttributeFn = std::mem::transmute(proc);
        let value: i32 = if dark { 1 } else { 0 };
        let _ = set_attribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

impl App {
    fn palette(&self) -> ThemeColors {
        ThemeColors::for_dark(self.dark)
    }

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

    fn refresh_window(&mut self) {
        self.update_pending_controls();
        self.invalidate_all();
    }

    fn show_window(&mut self) {
        crate::startup::mark_window_shown();
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                ShowWindow(self.hwnd, SW_SHOW);
            }
            SetForegroundWindow(self.hwnd);
        }
        // Snapshots do not repaint a hidden window. Refresh it now so it
        // shows the current state at once.
        self.refresh_window();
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
            AppendMenuW(
                menu,
                MF_STRING,
                ID_CHECK_UPDATES,
                wide("Check For Updates").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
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

    fn invalidate_controls(&self, ids: &[usize]) {
        unsafe {
            for &id in ids {
                let child = GetDlgItem(self.hwnd, id as i32);
                if !child.is_null() {
                    InvalidateRect(child, std::ptr::null(), 0);
                }
            }
        }
    }

    fn invalidate_all(&self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
        self.invalidate_controls(ALL_CONTROLS);
    }

    fn apply_window_theme(&self) {
        if !self.hwnd.is_null() {
            dwm_set_dark(self.hwnd, self.dark);
        }
    }

    fn refresh_theme(&mut self) {
        let dark = crate::theme::resolve_dark(self.config.theme, system_prefers_dark());
        if dark == self.dark {
            return;
        }
        self.dark = dark;
        self.brushes.refresh(dark);
        self.apply_window_theme();
        self.invalidate_all();
    }

    fn on_setting_change(&mut self) {
        if self.config.theme != AppTheme::System {
            return;
        }
        let dark = crate::theme::resolve_dark(self.config.theme, system_prefers_dark());
        if dark != self.dark {
            self.dark = dark;
            self.brushes.refresh(dark);
            self.apply_window_theme();
            self.invalidate_all();
        }
    }

    fn set_theme(&mut self, theme: AppTheme) {
        if theme == self.config.theme {
            return;
        }
        let mut updated = self.config.clone();
        updated.theme = theme;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            self.alert(
                "Appearance not saved",
                &format!("Cannot write {}: {e}", self.config_path.display()),
                DialogKind::Error,
            );
            return;
        }
        self.config = updated.clone();
        let _ = self.tx.send(Command::SaveConfig(updated));
        self.refresh_theme();
        self.invalidate_all();
    }

    fn drain_snapshots(&mut self) {
        let mut got_snapshot = false;
        let mut notice = None;
        while let Ok(mut snapshot) = self.rx.try_recv() {
            if let Some(n) = snapshot.notice.take() {
                notice = Some(n);
            }
            self.snapshot = Some(snapshot);
            got_snapshot = true;
        }
        if got_snapshot {
            let update = self.snapshot.as_ref().map(|s| {
                let mut tip = format!("Universal UPS Monitor - {} ({})", s.tray.label(), s.read_state);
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
            // A hidden or minimized window has nothing to paint. Skip the
            // control updates and invalidation so the idle path stays cheap.
            let window_active = unsafe {
                !self.hwnd.is_null()
                    && IsWindowVisible(self.hwnd) != 0
                    && IsIconic(self.hwnd) == 0
            };
            if window_active {
                self.update_pending_controls();
            }
        }
        if let Some(n) = notice {
            self.pending_notice = Some(n);
        }
        if !self.dialog_open {
            if let Some(n) = self.pending_notice.take() {
                self.shutting_down.store(false, Ordering::SeqCst);
                self.alert("Universal UPS Monitor", &n, DialogKind::Warning);
            }
        }
    }

    fn update_pending_controls(&self) {
        if self.hwnd.is_null() {
            return;
        }
        let pending = !self.show_settings
            && self
                .snapshot
                .as_ref()
                .map(|s| s.shutdown_pending)
                .unwrap_or(false);
        let show_cancel = !self.show_settings && pending;
        let show_shutdown = !self.show_settings && !pending;
        unsafe {
            let cancel = GetDlgItem(self.hwnd, ID_CANCEL_SHUTDOWN as i32);
            if !cancel.is_null() {
                ShowWindow(cancel, if show_cancel { SW_SHOW } else { SW_HIDE });
                EnableWindow(cancel, if show_cancel { 1 } else { 0 });
                InvalidateRect(cancel, std::ptr::null(), 0);
            }
            let shutdown = GetDlgItem(self.hwnd, ID_SHUTDOWN_NOW as i32);
            if !shutdown.is_null() {
                ShowWindow(shutdown, if show_shutdown { SW_SHOW } else { SW_HIDE });
                EnableWindow(shutdown, if show_shutdown { 1 } else { 0 });
                InvalidateRect(shutdown, std::ptr::null(), 0);
            }
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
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

    fn layout_controls(&self) {
        if self.hwnd.is_null() {
            return;
        }
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetClientRect(self.hwnd, &mut rect);
        }
        if rect.right <= 0 {
            return;
        }
        let monitor = monitor_layout(rect.right);
        let settings = settings_layout(rect.right);
        unsafe {
            move_child(self.hwnd, ID_MENU, Bounds::new(20, 14, 36, 32));
            move_child(self.hwnd, ID_MENU_ITEM, Bounds::new(20, 50, 190, 32));
            move_child(
                self.hwnd,
                ID_AUTO,
                Bounds::new(
                    monitor.shutdown.x + 16,
                    monitor.shutdown.y + 32,
                    monitor.shutdown.w - 32,
                    26,
                ),
            );
            for (id, field) in [
                (ID_THRESHOLD, monitor.fields[0]),
                (ID_DELAY, monitor.fields[1]),
                (ID_WARNING, monitor.fields[2]),
            ] {
                move_child(self.hwnd, id, field.inset(6, 3));
            }
            move_child(self.hwnd, ID_MODE_LOG, monitor.mode_log);
            move_child(self.hwnd, ID_MODE_REAL, monitor.mode_real);
            move_child(self.hwnd, ID_START_WITH_WINDOWS, monitor.start_os);
            move_child(self.hwnd, ID_START_MINIMIZED, monitor.start_minimized);
            move_child(self.hwnd, ID_SAVE, monitor.save);
            move_child(self.hwnd, ID_SHUTDOWN_NOW, monitor.shutdown_now);
            move_child(self.hwnd, ID_CANCEL_SHUTDOWN, monitor.cancel_shutdown);

            for (id, bounds) in [
                (ID_THEME_LIGHT, settings.theme_buttons[0]),
                (ID_THEME_DARK, settings.theme_buttons[1]),
                (ID_THEME_SYSTEM, settings.theme_buttons[2]),
            ] {
                move_child(self.hwnd, id, bounds);
            }
            move_child(self.hwnd, ID_UPDATE_AUTO, settings.update_auto);
            move_child(self.hwnd, ID_UPDATE_CHECK, settings.update_check);
            move_child(self.hwnd, ID_NOTIFY_ON_BATTERY, settings.notify_on_battery);
            move_child(self.hwnd, ID_DEBUG_LOGGING, settings.debug_logging);
            move_child(self.hwnd, ID_BACK, settings.back);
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
        self.layout_controls();
        self.update_pending_controls();
        self.invalidate_all();
    }

    fn menu_button_clicked(&mut self) {
        self.menu_open = !self.menu_open;
        self.show_control(ID_MENU_ITEM, self.menu_open);
        if self.menu_open {
            self.invalidate_controls(&[ID_MENU_ITEM]);
        }
        self.invalidate_controls(&[ID_MENU]);
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn menu_item_clicked(&mut self) {
        self.show_settings = !self.show_settings;
        self.apply_view();
    }

    fn close_menu(&mut self) {
        if !self.menu_open {
            return;
        }
        self.menu_open = false;
        self.show_control(ID_MENU_ITEM, false);
        self.invalidate_controls(&[ID_MENU]);
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn back_to_monitor(&mut self) {
        self.show_settings = false;
        self.apply_view();
    }

    fn load_form(&mut self) {
        let c = self.config.clone();
        self.auto_shutdown = c.shutdown_threshold_percent.is_some();
        self.real_shutdown = c.enable_shutdown && !c.dry_run;
        self.start_with_os = c.start_with_os;
        self.start_minimized = c.start_with_os && c.start_minimized;
        self.auto_check_updates = c.auto_check_updates;
        self.notify_when_on_battery = c.notify_when_on_battery;
        self.debug_logging = c.debug_logging;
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
        self.update_auto_controls();
        self.update_startup_controls();
        self.invalidate_all();
    }

    fn read_form(&self) -> Result<Config, String> {
        let mut c = self.config.clone();
        if self.auto_shutdown {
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
        c.dry_run = !self.real_shutdown;
        c.enable_shutdown = self.real_shutdown;
        c.start_with_os = self.start_with_os;
        c.start_minimized = self.start_with_os && self.start_minimized;
        c.auto_check_updates = self.auto_check_updates;
        c.notify_when_on_battery = self.notify_when_on_battery;
        c.debug_logging = self.debug_logging;
        c.validate()?;
        Ok(c)
    }

    fn update_auto_controls(&self) {
        if self.hwnd.is_null() {
            return;
        }
        let enabled = self.auto_shutdown;
        unsafe {
            for id in [
                ID_THRESHOLD,
                ID_DELAY,
                ID_WARNING,
                ID_MODE_LOG,
                ID_MODE_REAL,
            ] {
                let child = GetDlgItem(self.hwnd, id as i32);
                if !child.is_null() {
                    EnableWindow(child, if enabled { 1 } else { 0 });
                    InvalidateRect(child, std::ptr::null(), 0);
                }
            }
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn update_startup_controls(&self) {
        if self.hwnd.is_null() {
            return;
        }
        let enabled = self.start_with_os;
        unsafe {
            let child = GetDlgItem(self.hwnd, ID_START_MINIMIZED as i32);
            if !child.is_null() {
                EnableWindow(child, if enabled { 1 } else { 0 });
                InvalidateRect(child, std::ptr::null(), 0);
            }
        }
    }

    fn toggle_auto(&mut self) {
        self.auto_shutdown = !self.auto_shutdown;
        if self.auto_shutdown {
            let threshold = get_text(self.hwnd, ID_THRESHOLD);
            if crate::config::parse_battery_threshold(&threshold).is_err() {
                set_text(self.hwnd, ID_THRESHOLD, "20");
            }
        }
        self.update_auto_controls();
        self.invalidate_controls(&[ID_AUTO]);
    }

    fn toggle_start_with_windows(&mut self) {
        self.start_with_os = !self.start_with_os;
        if !self.start_with_os {
            self.start_minimized = false;
        }
        self.update_startup_controls();
        self.invalidate_controls(&[ID_START_WITH_WINDOWS, ID_START_MINIMIZED]);
    }

    fn toggle_start_minimized(&mut self) {
        if !self.start_with_os {
            return;
        }
        self.start_minimized = !self.start_minimized;
        self.invalidate_controls(&[ID_START_MINIMIZED]);
    }

    fn set_mode(&mut self, real: bool) {
        if !self.auto_shutdown || self.real_shutdown == real {
            return;
        }
        self.real_shutdown = real;
        self.invalidate_controls(&[ID_MODE_LOG, ID_MODE_REAL]);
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
        let was_real = self.config.shutdown_threshold_percent.is_some()
            && self.config.enable_shutdown
            && !self.config.dry_run;
        let is_real =
            c.shutdown_threshold_percent.is_some() && c.enable_shutdown && !c.dry_run;
        if is_real && !was_real {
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
        let startup_changed = c.start_with_os != self.config.start_with_os;
        let startup_error = if startup_changed {
            crate::startup::set_enabled(c.start_with_os, &self.config_path).err()
        } else {
            None
        };
        let mut saved = c;
        if startup_error.is_some() {
            saved.start_with_os = self.config.start_with_os;
            saved.start_minimized = self.config.start_minimized;
        }
        if let Err(e) = Config::save(&self.config_path, &saved) {
            if startup_changed && startup_error.is_none() {
                let _ = crate::startup::set_enabled(self.config.start_with_os, &self.config_path);
            }
            self.alert(
                "Settings not saved",
                &format!("Cannot write {}: {e}", self.config_path.display()),
                DialogKind::Error,
            );
            return;
        }
        let previous_auto_check = self.config.auto_check_updates;
        self.config = saved.clone();
        if saved.auto_check_updates && !previous_auto_check {
            self.last_update_check = None;
        }
        let _ = self.tx.send(Command::SaveConfig(saved));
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
        let warning = self.config.shutdown_warning_seconds;
        let message = if warning == 0 {
            "Windows will shut down immediately.\n\nContinue?".to_string()
        } else {
            format!(
                "Windows will shut down after a {warning}-second warning period.\n\nContinue?"
            )
        };
        if self.confirm(
            "Shut down Windows now?",
            &message,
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
        let result = gui_dialog(self.hwnd, title, text, kind, primary, self.dark);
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
                InvalidateRect(button, std::ptr::null(), 0);
            }
        }
    }

    fn set_update_button_enabled(&self, enabled: bool) {
        unsafe {
            let button = GetDlgItem(self.hwnd, ID_UPDATE_CHECK as i32);
            if !button.is_null() {
                EnableWindow(button, if enabled { 1 } else { 0 });
                InvalidateRect(button, std::ptr::null(), 0);
            }
        }
    }

    fn toggle_update_auto(&mut self) {
        self.auto_check_updates = !self.auto_check_updates;
        self.persist_auto_check();
        self.invalidate_controls(&[ID_UPDATE_AUTO]);
    }

    fn persist_auto_check(&mut self) {
        let enabled = self.auto_check_updates;
        if enabled == self.config.auto_check_updates {
            return;
        }
        let mut updated = self.config.clone();
        updated.auto_check_updates = enabled;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            self.auto_check_updates = self.config.auto_check_updates;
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

    fn toggle_debug_logging(&mut self) {
        self.debug_logging = !self.debug_logging;
        let enabled = self.debug_logging;
        if enabled != self.config.debug_logging {
            let mut updated = self.config.clone();
            updated.debug_logging = enabled;
            if let Err(e) = Config::save(&self.config_path, &updated) {
                self.debug_logging = self.config.debug_logging;
                self.alert(
                    "Debug logging not saved",
                    &format!("Cannot write {}: {e}", self.config_path.display()),
                    DialogKind::Error,
                );
            } else {
                self.config = updated.clone();
                let _ = self.tx.send(Command::SaveConfig(updated));
            }
        }
        self.invalidate_controls(&[ID_DEBUG_LOGGING]);
    }

    fn toggle_notify_on_battery(&mut self) {
        self.notify_when_on_battery = !self.notify_when_on_battery;
        let enabled = self.notify_when_on_battery;
        if enabled != self.config.notify_when_on_battery {
            let mut updated = self.config.clone();
            updated.notify_when_on_battery = enabled;
            if let Err(e) = Config::save(&self.config_path, &updated) {
                self.notify_when_on_battery = self.config.notify_when_on_battery;
                self.alert(
                    "Notification setting not saved",
                    &format!("Cannot write {}: {e}", self.config_path.display()),
                    DialogKind::Error,
                );
            } else {
                self.config = updated.clone();
                let _ = self.tx.send(Command::SaveConfig(updated));
            }
        }
        self.invalidate_controls(&[ID_NOTIFY_ON_BATTERY]);
    }

    fn start_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.update_status = "Checking for updates...".to_string();
        self.set_update_button_enabled(false);
        self.last_update_check = Some(Instant::now());
        self.updates.check();
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn tray_check_updates(&mut self) {
        self.show_settings = true;
        self.menu_open = false;
        self.show_window();
        self.apply_view();
        self.request_update_check();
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
        if !self.config.auto_check_updates || self.update_busy || self.dialog_open {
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
        let mut changed = false;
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
            changed = true;
        }
        if changed {
            unsafe {
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            }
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

/// Run the GUI. Blocks until the user exits the monitor.
pub fn run(
    config: Config,
    config_path: PathBuf,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    shutting_down: Arc<AtomicBool>,
    launched_by_startup: bool,
) -> Result<(), String> {
    let launched_by_startup =
        launched_by_startup || crate::startup::launched_from_startup_entry();
    if config.start_with_os {
        let _ = crate::startup::refresh(&config_path);
    }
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
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: main_class.as_ptr(),
        };
        if RegisterClassW(&wc) == 0 {
            return Err(format!(
                "RegisterClassW failed (Windows error {})",
                GetLastError()
            ));
        }

        let dark = crate::theme::resolve_dark(config.theme, system_prefers_dark());
        let auto_shutdown = config.shutdown_threshold_percent.is_some();
        let real_shutdown = config.enable_shutdown && !config.dry_run;
        let start_with_os = config.start_with_os;
        let start_minimized = config.start_with_os && config.start_minimized;
        let start_hidden = crate::startup::should_start_hidden(
            launched_by_startup,
            config.start_with_os,
            config.start_minimized,
        );
        crate::startup::set_started_hidden(start_hidden);
        let auto_check_updates = config.auto_check_updates;
        let notify_when_on_battery = config.notify_when_on_battery;
        let debug_logging = config.debug_logging;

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
            brushes: Brushes::new(dark),
            dark,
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
            auto_shutdown,
            real_shutdown,
            start_with_os,
            start_minimized,
            auto_check_updates,
            notify_when_on_battery,
            debug_logging,
        });

        let (x, y) = center_on_parent(std::ptr::null_mut(), WINDOW_WIDTH, WINDOW_HEIGHT);
        let title = wide("Universal UPS Monitor");
        let hwnd = CreateWindowExW(
            0,
            main_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED
                | WS_CAPTION
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_THICKFRAME
                | WS_CLIPCHILDREN,
            x,
            y,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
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
        app.apply_window_theme();
        app.apply_view();
        app.load_form();
        app.update_pending_controls();
        if !app.set_tray(
            TrayState::NotConnected,
            "Universal UPS Monitor - waiting for UPS",
        ) {
            return Err(format!(
                "Shell_NotifyIconW failed (Windows error {})",
                GetLastError()
            ));
        }
        SetTimer(hwnd, TIMER_ID, UPDATE_CHECK_TIMER_MS, None);
        app.maybe_auto_update_check();
        if !start_hidden {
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
    let ownerdraw = WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32;
    let hidden_ownerdraw = WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32;
    let edit = WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32;
    let add_button = |id: usize, text: &str, style: u32| {
        add_control(
            hwnd,
            hinstance,
            fonts.label,
            id,
            "BUTTON",
            text,
            style,
            0,
            0,
            10,
            10,
        );
    };

    add_button(ID_MENU, "", ownerdraw);
    add_button(ID_MENU_ITEM, "App Settings", hidden_ownerdraw);

    add_button(ID_AUTO, "Enable automatic shutdown", ownerdraw);
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_THRESHOLD,
        "EDIT",
        "20",
        edit,
        0,
        0,
        10,
        10,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_DELAY,
        "EDIT",
        "0",
        edit,
        0,
        0,
        10,
        10,
    );
    add_control(
        hwnd,
        hinstance,
        fonts.label,
        ID_WARNING,
        "EDIT",
        "30",
        edit,
        0,
        0,
        10,
        10,
    );
    add_button(ID_MODE_LOG, "Log only (no shutdown)", ownerdraw);
    add_button(ID_MODE_REAL, "Real shutdown", ownerdraw);
    add_button(ID_START_WITH_WINDOWS, "Start with Windows", ownerdraw);
    add_button(ID_START_MINIMIZED, "Start minimized to tray", ownerdraw);
    add_button(ID_SAVE, "Save settings", ownerdraw);
    add_button(ID_SHUTDOWN_NOW, "Shut down now", ownerdraw);
    add_button(ID_CANCEL_SHUTDOWN, "Cancel shutdown", hidden_ownerdraw);

    add_button(ID_THEME_LIGHT, "Light", ownerdraw);
    add_button(ID_THEME_DARK, "Dark", ownerdraw);
    add_button(ID_THEME_SYSTEM, "System", ownerdraw);
    add_button(ID_UPDATE_AUTO, "Automatically Check For Updates", ownerdraw);
    add_button(ID_UPDATE_CHECK, "Check For Updates", ownerdraw);
    add_button(ID_NOTIFY_ON_BATTERY, "Notify When On Battery", ownerdraw);
    add_button(ID_DEBUG_LOGGING, "Debug Logging", ownerdraw);
    add_button(ID_BACK, "Back to Monitor", ownerdraw);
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

unsafe fn move_child(hwnd: HWND, id: usize, bounds: Bounds) {
    let child = GetDlgItem(hwnd, id as i32);
    if !child.is_null() {
        MoveWindow(child, bounds.x, bounds.y, bounds.w, bounds.h, 0);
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
        let app_ptr = cs.lpCreateParams as *mut App;
        if !app_ptr.is_null() {
            (*app_ptr).hwnd = hwnd;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let app_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if app_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *app_ptr;

    match msg {
        WM_SHOWWINDOW => {
            if wparam != 0 {
                crate::startup::mark_window_shown();
                app.refresh_window();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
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
        WM_ERASEBKGND => 1,
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam as *mut MINMAXINFO);
            info.ptMinTrackSize.x = MIN_TRACK_WIDTH;
            info.ptMinTrackSize.y = MIN_TRACK_HEIGHT;
            0
        }
        WM_SIZE => {
            if IsIconic(hwnd) == 0 {
                app.layout_controls();
                app.refresh_window();
            }
            0
        }
        WM_SETTINGCHANGE => {
            app.on_setting_change();
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_main(app, hwnd, hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            let id = GetDlgCtrlID(lparam as HWND) as usize;
            if matches!(id, ID_THRESHOLD | ID_DELAY | ID_WARNING) {
                let p = app.palette();
                SetBkColor(hdc, colorref(p.field_bg));
                SetTextColor(hdc, colorref(p.text));
                return app.brushes.field as LRESULT;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC => {
            let id = GetDlgCtrlID(lparam as HWND) as usize;
            if matches!(id, ID_THRESHOLD | ID_DELAY | ID_WARNING) {
                let hdc = wparam as HDC;
                let p = app.palette();
                SetBkColor(hdc, colorref(p.disabled_bg));
                SetTextColor(hdc, colorref(p.disabled_text));
                return app.brushes.disabled_field as LRESULT;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            draw_owned_button(app, dis)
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
                    app.alert("Universal UPS Monitor", &n, DialogKind::Warning);
                }
            }
            0
        }
        WM_ON_BATTERY => {
            show_on_battery_notification(app);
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
        WM_LBUTTONDOWN => {
            app.close_menu();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            if app.menu_open && id != ID_MENU && id != ID_MENU_ITEM {
                app.close_menu();
            }
            match id {
                ID_OPEN => app.show_window(),
                ID_CHECK_UPDATES => app.tray_check_updates(),
                ID_EXIT => app.exit(),
                ID_MENU => app.menu_button_clicked(),
                ID_MENU_ITEM => app.menu_item_clicked(),
                ID_BACK => app.back_to_monitor(),
                ID_SAVE => app.save(),
                ID_AUTO => app.toggle_auto(),
                ID_MODE_LOG => app.set_mode(false),
                ID_MODE_REAL => app.set_mode(true),
                ID_START_WITH_WINDOWS => app.toggle_start_with_windows(),
                ID_START_MINIMIZED => app.toggle_start_minimized(),
                ID_UPDATE_AUTO => app.toggle_update_auto(),
                ID_NOTIFY_ON_BATTERY => app.toggle_notify_on_battery(),
                ID_DEBUG_LOGGING => app.toggle_debug_logging(),
                ID_SHUTDOWN_NOW => app.request_shutdown(),
                ID_CANCEL_SHUTDOWN => app.cancel_shutdown(),
                ID_UPDATE_CHECK => app.request_update_check(),
                ID_THEME_LIGHT => app.set_theme(AppTheme::Light),
                ID_THEME_DARK => app.set_theme(AppTheme::Dark),
                ID_THEME_SYSTEM => app.set_theme(AppTheme::System),
                _ => {}
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_main(app: &App, hwnd: HWND, hdc: HDC) {
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let w = rc.right.max(1);
    let h = rc.bottom.max(1);
    let mem = CreateCompatibleDC(hdc);
    if mem.is_null() {
        return;
    }
    let bitmap = CreateCompatibleBitmap(hdc, w, h);
    if bitmap.is_null() {
        DeleteDC(mem);
        return;
    }
    let old_bitmap = SelectObject(mem, bitmap as HGDIOBJ);
    let p = app.palette();
    let c = Canvas::new(mem, p);
    c.fill(Bounds::new(0, 0, w, h), p.bg);
    draw_header(&c, app, w);
    if app.show_settings {
        draw_settings_page(&c, app, w, h);
    } else {
        draw_monitor_page(&c, app, w, h);
    }
    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_bitmap);
    DeleteObject(bitmap as HGDIOBJ);
    DeleteDC(mem);
}

fn draw_header(c: &Canvas, app: &App, width: i32) {
    let p = c.p;
    let version = format!("Version {}", crate::update::CURRENT_VERSION);
    c.text(
        "Universal UPS Monitor",
        Bounds::new(68, 10, (width - 92).max(100), 32),
        app.fonts.title,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.text(
        &version,
        Bounds::new(68, 39, (width - 92).max(100), 20),
        app.fonts.subtitle,
        p.muted,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
}

fn draw_footer(c: &Canvas, app: &App, width: i32, height: i32, min_y: i32) {
    let p = c.p;
    let y = (height - 24).max(min_y);
    c.text(
        "Close hides this window. The tray icon stays.",
        Bounds::new(MARGIN_X + 4, y, (width - 2 * MARGIN_X - 8).max(100), 18),
        app.fonts.small,
        p.muted,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
}

fn reading_display(app: &App, p: &ThemeColors) -> (usize, String, String, Rgb, bool) {
    let Some(snapshot) = app.snapshot.as_ref() else {
        return (
            0,
            "Waiting for UPS".to_string(),
            "Waiting for the first reading...".to_string(),
            p.text,
            false,
        );
    };
    let summary = snapshot.reading.summary();
    let headline = summary.to_string();
    if snapshot.read_state != "OK" {
        if snapshot.read_state.starts_with("STALE") {
            return (1, headline, snapshot.read_state.clone(), p.warning, true);
        }
        return (0, headline, snapshot.read_state.clone(), p.danger, true);
    }
    match summary {
        crate::model::Summary::Online => (
            2,
            headline,
            "AC power connected".to_string(),
            p.success,
            false,
        ),
        crate::model::Summary::OnBattery => (
            1,
            headline,
            "Running on battery power".to_string(),
            p.warning,
            false,
        ),
        crate::model::Summary::Unknown => (
            0,
            headline,
            "UPS status unavailable".to_string(),
            p.danger,
            false,
        ),
        crate::model::Summary::Inconsistent => (
            0,
            headline,
            "AC and battery status disagree".to_string(),
            p.danger,
            false,
        ),
    }
}

fn metric_display<T: Copy>(
    field: Option<&crate::model::Field<T>>,
    format: impl Fn(T) -> String,
) -> (String, Option<String>, bool) {
    match field {
        None => ("—".to_string(), None, false),
        Some(crate::model::Field::Available { value, .. }) => (format(*value), None, true),
        Some(crate::model::Field::Unavailable { reason }) => (
            "Unavailable".to_string(),
            Some(reason.clone()).filter(|r| !r.is_empty()),
            false,
        ),
    }
}

fn detail_value<T: Copy>(
    field: &crate::model::Field<T>,
    format: impl Fn(T) -> String,
) -> (String, bool) {
    match field.value() {
        Some(value) => (format(value), true),
        None => ("Unavailable".to_string(), false),
    }
}

fn bool_detail(field: &crate::model::Field<bool>) -> (String, bool) {
    detail_value(field, |value| if value { "Yes".into() } else { "No".into() })
}

fn draw_monitor_page(c: &Canvas, app: &App, w: i32, h: i32) {
    let p = c.p;
    let layout = monitor_layout(w);
    let fonts = &app.fonts;

    // Status card.
    let status = layout.status;
    c.round(status, 10, p.surface, p.border, 1);
    let (icon_idx, headline, subline, accent, warning_state) = reading_display(app, &p);
    let icon = app.icons[icon_idx].unwrap_or(0);
    if icon != 0 {
        unsafe {
            DrawIconEx(
                c.hdc,
                status.x + 18,
                status.y + (status.h - 44) / 2,
                icon as *mut c_void,
                44,
                44,
                0,
                std::ptr::null_mut(),
                DI_NORMAL,
            );
        }
    }
    c.text(
        &headline,
        Bounds::new(status.x + 76, status.y + 12, status.w - 94, 32),
        fonts.status,
        accent,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.text(
        &subline,
        Bounds::new(status.x + 76, status.y + 45, status.w - 94, 22),
        fonts.subtitle,
        if warning_state { accent } else { p.muted },
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );

    // Metric cards.
    let snapshot = app.snapshot.as_ref();
    let titles = ["Battery charge", "Runtime remaining", "Load"];
    let metrics = [
        metric_display(
            snapshot.map(|s| &s.reading.charge_percent),
            |value| format!("{value}%"),
        ),
        metric_display(
            snapshot.map(|s| &s.reading.runtime_seconds),
            |value| format!("{:.1} min", value as f64 / 60.0),
        ),
        metric_display(snapshot.map(|s| &s.reading.load_percent), |value| {
            format!("{value}%")
        }),
    ];
    for (i, card) in layout.metrics.iter().enumerate() {
        c.round(*card, 10, p.surface, p.border, 1);
        c.text(
            titles[i],
            Bounds::new(card.x + 14, card.y + 10, card.w - 28, 18),
            fonts.small,
            p.muted,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let (main, detail, available) = &metrics[i];
        let waiting = main == "—";
        let value_font = if *available || waiting {
            fonts.metric
        } else {
            fonts.value
        };
        c.text(
            main,
            Bounds::new(card.x + 14, card.y + 30, card.w - 28, 32),
            value_font,
            if *available { p.text } else { p.muted },
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        if let Some(reason) = detail {
            c.text(
                reason,
                Bounds::new(card.x + 14, card.y + 60, card.w - 28, 14),
                fonts.small,
                p.muted,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
    }

    // Details card.
    let details = layout.details;
    c.round(details, 10, p.surface, p.border, 1);
    c.text(
        "Power details",
        Bounds::new(details.x + 16, details.y + 8, details.w - 32, 22),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    if let Some(snapshot) = app.snapshot.as_ref() {
        let reading = &snapshot.reading;
        let col2_label = details.x + details.w / 2;
        let col2_value = col2_label + 112;
        let col1_label = details.x + 16;
        let col1_value = col1_label + 112;
        let rows = [details.y + 36, details.y + 60, details.y + 84];
        let draw_pair = |y: i32,
                         label1: &str,
                         value1: &str,
                         value1_color: Rgb,
                         label2: &str,
                         value2: &str,
                         value2_color: Rgb| {
            c.text(
                label1,
                Bounds::new(col1_label, y, 110, 20),
                fonts.small,
                p.muted,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            c.text(
                value1,
                Bounds::new(col1_value, y, (col2_label - 8) - col1_value, 20),
                fonts.value,
                value1_color,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            c.text(
                label2,
                Bounds::new(col2_label, y, 108, 20),
                fonts.small,
                p.muted,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            c.text(
                value2,
                Bounds::new(col2_value, y, (details.right() - 16) - col2_value, 20),
                fonts.value,
                value2_color,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
        };

        let (ac, ac_ok) = bool_detail(&reading.ac_present);
        let ac_color = if !ac_ok {
            p.muted
        } else if ac == "No" {
            p.warning
        } else {
            p.text
        };
        let (battery, battery_ok) = bool_detail(&reading.on_battery);
        let battery_color = if !battery_ok {
            p.muted
        } else if battery == "Yes" {
            p.warning
        } else {
            p.text
        };
        draw_pair(
            rows[0],
            "AC present",
            &ac,
            ac_color,
            "On battery",
            &battery,
            battery_color,
        );

        let (input, input_ok) = detail_value(&reading.input_voltage, |v| format!("{v} V"));
        let (output, output_ok) = detail_value(&reading.output_voltage, |v| format!("{v} V"));
        draw_pair(
            rows[1],
            "Input voltage",
            &input,
            if input_ok { p.text } else { p.muted },
            "Output voltage",
            &output,
            if output_ok { p.text } else { p.muted },
        );

        let updated = crate::logging::system_time_string(reading.read_at, false);
        let time = updated.split(' ').nth(1).unwrap_or(&updated).to_string();
        let (auto_text, auto_color) = if snapshot.auto_shutdown {
            ("Armed", p.text)
        } else {
            ("Off", p.muted)
        };
        draw_pair(
            rows[2],
            "Last updated",
            &time,
            p.text,
            "Auto-shutdown",
            auto_text,
            auto_color,
        );
        c.text(
            &format!("Connected UPS: {}", reading.device.label()),
            Bounds::new(details.x + 16, details.y + 105, details.w - 32, 16),
            fonts.small,
            p.muted,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    } else {
        c.text(
            "No reading yet. Waiting for the first UPS reading.",
            Bounds::new(details.x + 16, details.y + 38, details.w - 32, 24),
            fonts.label,
            p.muted,
            DT_LEFT | DT_WORDBREAK,
        );
        c.text(
            "Connected UPS: Waiting for UPS",
            Bounds::new(details.x + 16, details.y + 105, details.w - 32, 16),
            fonts.small,
            p.muted,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    // Automatic shutdown card.
    let shutdown = layout.shutdown;
    c.round(shutdown, 10, p.surface, p.border, 1);
    c.text(
        "Automatic shutdown",
        Bounds::new(shutdown.x + 16, shutdown.y + 8, shutdown.w - 32, 22),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    let control_text = if app.auto_shutdown {
        p.text
    } else {
        p.disabled_text
    };
    let label_text = if app.auto_shutdown {
        p.muted
    } else {
        p.disabled_text
    };
    let field_labels = [
        "Shutdown threshold (%)",
        "Delay after threshold (s)",
        "Warning duration (s)",
    ];
    for (i, field) in layout.fields.iter().enumerate() {
        c.text(
            field_labels[i],
            Bounds::new(field.x, field.y - 19, field.w, 16),
            fonts.small,
            label_text,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let (fill, border) = if app.auto_shutdown {
            (p.field_bg, p.border)
        } else {
            (p.disabled_bg, p.border)
        };
        c.round(*field, 6, fill, border, 1);
    }
    c.text(
        "Action at this level",
        Bounds::new(
            shutdown.x + 16,
            shutdown.y + 112,
            140,
            24,
        ),
        fonts.label,
        control_text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.line(
        shutdown.x + 16,
        shutdown.y + 148,
        shutdown.right() - 16,
        shutdown.y + 148,
        p.border,
    );
    let pending = app
        .snapshot
        .as_ref()
        .map(|s| s.shutdown_pending)
        .unwrap_or(false);
    if pending {
        c.text(
            "Shutdown pending. Click Cancel shutdown to stop it.",
            Bounds::new(
                shutdown.x + 16,
                shutdown.y + 185,
                shutdown.w - 32,
                18,
            ),
            fonts.small,
            p.danger,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    draw_footer(c, app, w, h, 646);
}

fn draw_settings_page(c: &Canvas, app: &App, w: i32, h: i32) {
    let p = c.p;
    let layout = settings_layout(w);
    let fonts = &app.fonts;

    c.text(
        "App Settings",
        layout.heading,
        fonts.page,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );

    let appearance = layout.appearance;
    c.round(appearance, 10, p.surface, p.border, 1);
    c.text(
        "Appearance",
        Bounds::new(appearance.x + 18, appearance.y + 10, appearance.w - 36, 22),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.text(
        "Theme",
        Bounds::new(appearance.x + 18, appearance.y + 34, appearance.w - 36, 16),
        fonts.small,
        p.muted,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER,
    );
    c.text(
        "System follows the Windows appearance preference.",
        Bounds::new(appearance.x + 18, appearance.y + 96, appearance.w - 36, 16),
        fonts.small,
        p.muted,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );

    let notifications = layout.notifications;
    c.round(notifications, 10, p.surface, p.border, 1);
    c.text(
        "Notifications",
        Bounds::new(
            notifications.x + 18,
            notifications.y + 10,
            notifications.w - 36,
            22,
        ),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.text(
        "Show a notification with sound when the UPS switches to battery.",
        Bounds::new(
            notifications.x + 18,
            notifications.y + 66,
            notifications.w - 36,
            28,
        ),
        fonts.small,
        p.muted,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );

    let updates = layout.updates;
    c.round(updates, 10, p.surface, p.border, 1);
    c.text(
        "Updates",
        Bounds::new(updates.x + 18, updates.y + 10, updates.w - 36, 22),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    let status_color = if app.update_status.starts_with("Update failed") {
        p.danger
    } else if app.update_status.starts_with("Version ") {
        p.accent
    } else {
        p.muted
    };
    c.text(
        &app.update_status,
        Bounds::new(updates.x + 18, updates.y + 104, updates.w - 36, 28),
        fonts.small,
        status_color,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );

    let debug = layout.debug;
    c.round(debug, 10, p.surface, p.border, 1);
    c.text(
        "Debug",
        Bounds::new(debug.x + 18, debug.y + 10, debug.w - 36, 22),
        fonts.section,
        p.text,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    c.text(
        "When off, no log or status files are written while the app runs.",
        Bounds::new(debug.x + 18, debug.y + 68, debug.w - 36, 30),
        fonts.small,
        p.muted,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );

    draw_footer(c, app, w, h, 662);
}

unsafe fn draw_owned_button(app: &App, dis: &DRAWITEMSTRUCT) -> LRESULT {
    let id = dis.CtlID as usize;
    let p = app.palette();
    let c = Canvas::new(dis.hDC, p);
    let bounds = Bounds::new(
        dis.rcItem.left,
        dis.rcItem.top,
        dis.rcItem.right - dis.rcItem.left,
        dis.rcItem.bottom - dis.rcItem.top,
    );
    let disabled = dis.itemState & ODS_DISABLED != 0;
    let pressed = dis.itemState & ODS_SELECTED != 0;
    let font = app.fonts.button;

    match id {
        ID_MENU => {
            c.fill(bounds, p.bg);
            let bg = if pressed || app.menu_open {
                p.secondary_pressed
            } else {
                p.secondary
            };
            c.round(bounds, 7, bg, bg, 1);
            let center_y = bounds.y + bounds.h / 2;
            for offset in [-5, 0, 5] {
                c.line(
                    bounds.x + 9,
                    center_y + offset,
                    bounds.right() - 9,
                    center_y + offset,
                    p.text,
                );
            }
        }
        ID_MENU_ITEM => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.bg,
            if app.show_settings {
                "Back to Monitor"
            } else {
                "App Settings"
            },
            p.surface,
            p.secondary_pressed,
            p.border,
            p.text,
            pressed,
            disabled,
        ),
        ID_SAVE => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.surface,
            "Save settings",
            p.accent,
            p.accent_pressed,
            p.accent,
            p.on_accent,
            pressed,
            disabled,
        ),
        ID_SHUTDOWN_NOW => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.surface,
            "Shut down now",
            p.danger_bg,
            p.danger_bg_pressed,
            p.danger_bg,
            p.on_danger,
            pressed,
            disabled,
        ),
        ID_CANCEL_SHUTDOWN => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.surface,
            "Cancel shutdown",
            p.secondary,
            p.secondary_pressed,
            p.border,
            p.secondary_text,
            pressed,
            disabled,
        ),
        ID_BACK => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.bg,
            "Back to Monitor",
            p.secondary,
            p.secondary_pressed,
            p.border,
            p.secondary_text,
            pressed,
            disabled,
        ),
        ID_UPDATE_CHECK => draw_action_button(
            &c,
            &p,
            bounds,
            font,
            p.surface,
            "Check For Updates",
            p.secondary,
            p.secondary_pressed,
            p.border,
            p.secondary_text,
            pressed,
            disabled,
        ),
        ID_AUTO => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Enable automatic shutdown",
            app.auto_shutdown,
            disabled,
        ),
        ID_START_WITH_WINDOWS => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Start with Windows",
            app.start_with_os,
            disabled,
        ),
        ID_START_MINIMIZED => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Start minimized to tray",
            app.start_minimized,
            disabled,
        ),
        ID_UPDATE_AUTO => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Automatically Check For Updates",
            app.auto_check_updates,
            disabled,
        ),
        ID_DEBUG_LOGGING => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Debug Logging",
            app.debug_logging,
            disabled,
        ),
        ID_NOTIFY_ON_BATTERY => draw_toggle_row(
            &c,
            &p,
            bounds,
            app.fonts.label,
            "Notify When On Battery",
            app.notify_when_on_battery,
            disabled,
        ),
        ID_MODE_LOG => draw_segmented_button(
            &c,
            &p,
            bounds,
            font,
            "Log only (no shutdown)",
            !app.real_shutdown,
            disabled,
            pressed,
        ),
        ID_MODE_REAL => draw_segmented_button(
            &c,
            &p,
            bounds,
            font,
            "Real shutdown",
            app.real_shutdown,
            disabled,
            pressed,
        ),
        ID_THEME_LIGHT => draw_segmented_button(
            &c,
            &p,
            bounds,
            font,
            "Light",
            app.config.theme == AppTheme::Light,
            disabled,
            pressed,
        ),
        ID_THEME_DARK => draw_segmented_button(
            &c,
            &p,
            bounds,
            font,
            "Dark",
            app.config.theme == AppTheme::Dark,
            disabled,
            pressed,
        ),
        ID_THEME_SYSTEM => draw_segmented_button(
            &c,
            &p,
            bounds,
            font,
            "System",
            app.config.theme == AppTheme::System,
            disabled,
            pressed,
        ),
        _ => return 0,
    }
    1
}

#[allow(clippy::too_many_arguments)]
fn draw_action_button(
    c: &Canvas,
    p: &ThemeColors,
    bounds: Bounds,
    font: HFONT,
    parent_bg: Rgb,
    label: &str,
    fill: Rgb,
    pressed_fill: Rgb,
    border: Rgb,
    text: Rgb,
    pressed: bool,
    disabled: bool,
) {
    c.fill(bounds, parent_bg);
    let (fill_color, border_color, text_color) = if disabled {
        (p.disabled_bg, p.border, p.disabled_text)
    } else if pressed {
        (pressed_fill, border, text)
    } else {
        (fill, border, text)
    };
    c.round(bounds, 8, fill_color, border_color, 1);
    c.text(
        label,
        bounds,
        font,
        text_color,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
}

fn draw_toggle_row(
    c: &Canvas,
    p: &ThemeColors,
    bounds: Bounds,
    font: HFONT,
    label: &str,
    checked: bool,
    disabled: bool,
) {
    c.fill(bounds, p.surface);
    c.text(
        label,
        Bounds::new(bounds.x, bounds.y, (bounds.w - 54).max(0), bounds.h),
        font,
        if disabled { p.disabled_text } else { p.text },
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    let switch = Bounds::new(bounds.right() - 42, bounds.y + (bounds.h - 22) / 2, 42, 22);
    let (track, border) = if disabled {
        (p.disabled_bg, p.border)
    } else if checked {
        (p.accent, p.accent)
    } else {
        (p.secondary_pressed, p.border)
    };
    c.round(switch, 11, track, border, 1);
    let knob_size = 14;
    let knob_x = if checked {
        switch.right() - 4 - knob_size
    } else {
        switch.x + 4
    };
    let knob_y = switch.y + (switch.h - knob_size) / 2;
    let knob = if disabled {
        p.disabled_text
    } else if checked {
        p.on_accent
    } else if p.dark {
        p.text
    } else {
        p.surface
    };
    c.ellipse(Bounds::new(knob_x, knob_y, knob_size, knob_size), knob);
}

#[allow(clippy::too_many_arguments)]
fn draw_segmented_button(
    c: &Canvas,
    p: &ThemeColors,
    bounds: Bounds,
    font: HFONT,
    label: &str,
    selected: bool,
    disabled: bool,
    pressed: bool,
) {
    c.fill(bounds, p.surface);
    let (fill, border, text) = if disabled {
        (p.disabled_bg, p.border, p.disabled_text)
    } else if selected {
        (p.accent, p.accent, p.on_accent)
    } else if pressed {
        (p.secondary_pressed, p.border, p.text)
    } else {
        (p.surface_alt, p.border, p.text)
    };
    c.round(bounds, 8, fill, border, 1);
    c.text(
        label,
        bounds,
        font,
        text,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
}

fn gui_dialog(
    parent: HWND,
    title: &str,
    text: &str,
    kind: DialogKind,
    primary: &str,
    dark: bool,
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
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        let _ = RegisterClassW(&wc);

        let mut state = Box::new(DialogState::new(kind, title, text, primary, dark));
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
            wide("Universal UPS Monitor").as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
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
        dwm_set_dark(hwnd, dark);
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
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect);
            let w = rect.right.max(1);
            let h = rect.bottom.max(1);
            let mem = CreateCompatibleDC(hdc);
            if !mem.is_null() {
                let bitmap = CreateCompatibleBitmap(hdc, w, h);
                if !bitmap.is_null() {
                    let old_bitmap = SelectObject(mem, bitmap as HGDIOBJ);
                    let p = ThemeColors::for_dark(state.dark);
                    let c = Canvas::new(mem, p);
                    c.fill(Bounds::new(0, 0, w, h), p.bg);
                    c.text(
                        &state.title,
                        Bounds::new(22, 14, w - 44, 30),
                        state.title_font,
                        state.kind.title_color(&p),
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    c.text(
                        &state.text,
                        Bounds::new(22, 50, w - 44, (h - 50 - 76).max(20)),
                        state.text_font,
                        p.text,
                        DT_LEFT | DT_WORDBREAK,
                    );
                    c.line(22, h - 66, w - 22, h - 66, p.border);
                    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old_bitmap);
                    DeleteObject(bitmap as HGDIOBJ);
                }
                DeleteDC(mem);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            let p = ThemeColors::for_dark(state.dark);
            let c = Canvas::new(dis.hDC, p);
            let bounds = Bounds::new(
                dis.rcItem.left,
                dis.rcItem.top,
                dis.rcItem.right - dis.rcItem.left,
                dis.rcItem.bottom - dis.rcItem.top,
            );
            let pressed = dis.itemState & ODS_SELECTED != 0;
            let disabled = dis.itemState & ODS_DISABLED != 0;
            c.fill(bounds, p.bg);
            let (label, fill, pressed_fill, border, text) = if dis.CtlID == IDOK as u32 {
                let (fill, pressed_fill, text) = state.kind.primary_colors(&p);
                (
                    state.primary.as_str(),
                    fill,
                    pressed_fill,
                    fill,
                    text,
                )
            } else {
                (
                    "Cancel",
                    p.secondary,
                    p.secondary_pressed,
                    p.border,
                    p.secondary_text,
                )
            };
            let (fill_color, border_color, text_color) = if disabled {
                (p.disabled_bg, p.border, p.disabled_text)
            } else if pressed {
                (pressed_fill, border, text)
            } else {
                (fill, border, text)
            };
            c.round(bounds, 8, fill_color, border_color, 1);
            c.text(
                label,
                bounds,
                state.button_font,
                text_color,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            1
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

fn read_hkcu_dword(subkey: &str, name: &str) -> Option<u32> {
    unsafe {
        let subkey = wide(subkey);
        let name = wide(name);
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut value as *mut u32 as *mut c_void,
            &mut size,
        );
        if status == 0 {
            Some(value)
        } else {
            None
        }
    }
}

fn notifications_disabled() -> bool {
    read_hkcu_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\PushNotifications",
        "ToastEnabled",
    ) == Some(0)
        || read_hkcu_dword(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Notifications\\Settings",
            "NOC_GLOBAL_SETTING_TOASTS_ENABLED",
        ) == Some(0)
}

fn set_info_text(dest: &mut [u16], text: &str) {
    let units: Vec<u16> = text
        .encode_utf16()
        .take(dest.len().saturating_sub(1))
        .collect();
    for (slot, unit) in dest.iter_mut().zip(units.iter()) {
        *slot = *unit;
    }
    if let Some(end) = dest.get_mut(units.len()) {
        *end = 0;
    }
}

fn play_system_sound() {
    unsafe {
        MessageBeep(MB_ICONEXCLAMATION);
    }
}

fn show_on_battery_notification(app: &App) {
    if !app.tray_added || notifications_disabled() {
        play_system_sound();
        return;
    }
    let mut nid = notify_data(app.hwnd);
    nid.uFlags = NIF_INFO;
    set_info_text(&mut nid.szInfoTitle, "UPS on battery");
    set_info_text(
        &mut nid.szInfo,
        "AC power lost. The UPS is running on battery.",
    );
    nid.dwInfoFlags = NIIF_INFO;
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) } != 0;
    if !shown {
        play_system_sound();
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

/// Create a 32-bit icon with alpha from the cropped state image.
fn make_icon(state: TrayState) -> Option<isize> {
    unsafe {
        let size = crate::icons::SIZE as i32;
        let rgba = crate::icons::for_tray_state(state);
        if rgba.len() != (size as usize) * (size as usize) * 4 {
            return None;
        }
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let mut header: BITMAPV5HEADER = std::mem::zeroed();
        header.bV5Size = std::mem::size_of::<BITMAPV5HEADER>() as u32;
        header.bV5Width = size;
        header.bV5Height = -size;
        header.bV5Planes = 1;
        header.bV5BitCount = 32;
        header.bV5Compression = BI_BITFIELDS;
        header.bV5RedMask = 0x00FF_0000;
        header.bV5GreenMask = 0x0000_FF00;
        header.bV5BlueMask = 0x0000_00FF;
        header.bV5AlphaMask = 0xFF00_0000;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color = CreateDIBSection(
            screen,
            &header as *const BITMAPV5HEADER as *const BITMAPINFO,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        ReleaseDC(std::ptr::null_mut(), screen);
        if color.is_null() || bits.is_null() {
            if !color.is_null() {
                DeleteObject(color as HGDIOBJ);
            }
            return None;
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, rgba.len());
        for (src, dst) in rgba.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
            let alpha = src[3] as u32;
            dst[0] = ((src[2] as u32 * alpha + 127) / 255) as u8;
            dst[1] = ((src[1] as u32 * alpha + 127) / 255) as u8;
            dst[2] = ((src[0] as u32 * alpha + 127) / 255) as u8;
            dst[3] = src[3];
        }

        let mask_stride = ((size as usize + 15) / 16) * 2;
        let mask_bits = vec![0u8; mask_stride * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as *const c_void);
        if mask.is_null() {
            DeleteObject(color as HGDIOBJ);
            return None;
        }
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

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Show a startup error in a message box. The GUI has no console, so this is
/// the last-resort error path before the window exists.
pub fn show_error(text: &str) {
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide("Universal UPS Monitor").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Bring the existing GUI window to the front when a second copy starts.
/// The open command runs the normal show path and refreshes the window, so
/// a hidden window does not appear with old data or old button state.
pub fn activate_existing() {
    unsafe {
        let hwnd = FindWindowW(wide(CLASS_MAIN).as_ptr(), std::ptr::null());
        if hwnd.is_null() {
            return;
        }
        PostMessageW(hwnd, WM_COMMAND, ID_OPEN as WPARAM, 0);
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

/// Post an on-battery alert request to the GUI thread.
pub fn notify_on_battery() {
    let hwnd = MAIN_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_ON_BATTERY, 0, 0);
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
    fn tray_icons_are_created_from_assets() {
        for state in [TrayState::NotConnected, TrayState::AutoOff, TrayState::Good] {
            let icon = make_icon(state);
            assert!(icon.is_some());
            unsafe {
                DestroyIcon(icon.unwrap() as *mut c_void);
            }
        }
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
        c.notify_when_on_battery = false;
        c.theme = AppTheme::Dark;
        Config::save(&path, &c).unwrap();
        let loaded = Config::from_file(&path).unwrap();
        assert_eq!(loaded, c);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn layout_geometry_stays_inside_minimum_client_size() {
        let width = MIN_CLIENT_WIDTH + 2 * MARGIN_X;
        let monitor = monitor_layout(width);
        assert!(monitor.shutdown.bottom() <= 646);
        assert!(monitor.status.x >= MARGIN_X);
        assert!(monitor.metrics[2].right() <= width - MARGIN_X);
        let settings = settings_layout(width);
        assert!(settings.back.bottom() <= MIN_TRACK_HEIGHT - 60);
        assert!(settings.notifications.bottom() <= settings.updates.y);
        assert!(settings.updates.bottom() <= settings.debug.y);
        assert!(settings.theme_buttons[2].right() <= settings.appearance.right() - 18);
    }
}
