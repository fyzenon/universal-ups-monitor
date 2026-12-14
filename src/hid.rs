use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::SystemTime;

use windows_sys::core::NTSTATUS;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetInputReport, HidD_GetPreparsedData,
    HidD_GetProductString, HidP_GetCaps, HidP_GetSpecificButtonCaps, HidP_GetSpecificValueCaps,
    HidP_GetUsageValue, HidP_GetUsages, GUID_DEVINTERFACE_HID, HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS,
    HIDP_CAPS, HIDP_VALUE_CAPS, HidP_Input, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::model::{
    validate_charge, validate_load, validate_runtime, validate_voltage, DeviceInfo, Field, Reading,
};

const HIDP_STATUS_SUCCESS: NTSTATUS = 0x0011_0000;
const CYBERPOWER_VID: u16 = 0x0764;
const SX650U_PID: u16 = 0x0501;
const USAGE_PAGE_POWER_DEVICE: u16 = 0x84;
const USAGE_PAGE_BATTERY_SYSTEM: u16 = 0x85;
const USAGE_UPS: u16 = 0x04;
const USAGE_VOLTAGE: u16 = 0x30;
const USAGE_PERCENT_LOAD: u16 = 0x35;
const USAGE_DISCHARGING: u16 = 0x45;
const USAGE_REMAINING_CAPACITY: u16 = 0x66;
const USAGE_RUNTIME_TO_EMPTY: u16 = 0x68;
const USAGE_AC_PRESENT: u16 = 0xD0;
const REPORT_STATUS: u8 = 0x22;
const REPORT_CHARGE: u8 = 0x20;
const REPORT_RUNTIME: u8 = 0x21;
const REPORT_VOLTAGE: u8 = 0x23;
const REPORT_LOAD: u8 = 0x25;
const LINK_POWER_SUMMARY: u16 = 1;
const LINK_PRESENT_STATUS: u16 = 2;
const LINK_INPUT: u16 = 3;
const LINK_OUTPUT: u16 = 4;

#[derive(Debug)]
pub enum HidError {
    NotFound,
    OpenFailed(u32),
    NotUps,
    CapsFailed(NTSTATUS),
    Disconnected(u32),
}

impl std::fmt::Display for HidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(
                f,
                "CyberPower UPS HID device not found (VID_0764 PID_0501)"
            ),
            Self::OpenFailed(code) => write!(f, "cannot open HID device (Windows error {code})"),
            Self::NotUps => write!(
                f,
                "HID device found but it is not a UPS collection (usage page 0x84 usage 0x04)"
            ),
            Self::CapsFailed(status) => {
                write!(f, "HidP_GetCaps failed (NTSTATUS 0x{status:08X})")
            }
            Self::Disconnected(code) => {
                write!(f, "device disconnected (Windows error {code})")
            }
        }
    }
}

impl std::error::Error for HidError {}

#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    pub ac_present: bool,
    pub discharging: bool,
    pub charge: bool,
    pub runtime: bool,
    pub input_voltage: bool,
    pub output_voltage: bool,
    pub load: bool,
}

impl Capabilities {
    fn detect(pp: PHIDP_PREPARSED_DATA) -> Self {
        Self {
            ac_present: has_button_cap(
                pp,
                USAGE_PAGE_BATTERY_SYSTEM,
                LINK_PRESENT_STATUS,
                USAGE_AC_PRESENT,
            ),
            discharging: has_button_cap(
                pp,
                USAGE_PAGE_BATTERY_SYSTEM,
                LINK_PRESENT_STATUS,
                USAGE_DISCHARGING,
            ),
            charge: has_value_cap(
                pp,
                USAGE_PAGE_BATTERY_SYSTEM,
                LINK_POWER_SUMMARY,
                USAGE_REMAINING_CAPACITY,
            ),
            runtime: has_value_cap(
                pp,
                USAGE_PAGE_BATTERY_SYSTEM,
                LINK_POWER_SUMMARY,
                USAGE_RUNTIME_TO_EMPTY,
            ),
            input_voltage: has_value_cap(
                pp,
                USAGE_PAGE_POWER_DEVICE,
                LINK_INPUT,
                USAGE_VOLTAGE,
            ),
            output_voltage: has_value_cap(
                pp,
                USAGE_PAGE_POWER_DEVICE,
                LINK_OUTPUT,
                USAGE_VOLTAGE,
            ),
            load: has_value_cap(
                pp,
                USAGE_PAGE_POWER_DEVICE,
                LINK_OUTPUT,
                USAGE_PERCENT_LOAD,
            ),
        }
    }
}

pub struct HidDevice {
    handle: HANDLE,
    pp: PHIDP_PREPARSED_DATA,
    caps: HIDP_CAPS,
    info: DeviceInfo,
    capabilities: Capabilities,
}

impl HidDevice {
    pub fn open() -> Result<Self, HidError> {
        unsafe {
            let set = SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_HID,
                null(),
                null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == -1isize {
                return Err(HidError::OpenFailed(GetLastError()));
            }

            let mut index = 0u32;
            let mut open_error: Option<u32> = None;
            let mut preparsed_error: Option<u32> = None;
            let mut saw_matching = false;

            loop {
                let mut did: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                did.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(
                    set,
                    null(),
                    &GUID_DEVINTERFACE_HID,
                    index,
                    &mut did,
                ) == 0
                {
                    break;
                }
                index += 1;

                let mut required = 0u32;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &did,
                    null_mut(),
                    0,
                    &mut required,
                    null_mut(),
                );
                if required == 0 {
                    continue;
                }

                let mut buffer = vec![0u8; required as usize];
                let detail = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &did,
                    detail,
                    required,
                    &mut required,
                    null_mut(),
                ) == 0
                {
                    continue;
                }

                // SP_DEVICE_INTERFACE_DETAIL_DATA_W.DevicePath starts at byte 4.
                let path = read_wide_string(buffer.as_ptr().add(4) as *const u16);
                let path_lower = path.to_ascii_lowercase();
                let is_target =
                    path_lower.contains("vid_0764") && path_lower.contains("pid_0501");
                let path_wide = to_wide(&path);
                let handle = CreateFileW(
                    path_wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    if is_target {
                        open_error = Some(GetLastError());
                    }
                    continue;
                }

                let mut attrs: HIDD_ATTRIBUTES = std::mem::zeroed();
                attrs.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
                if HidD_GetAttributes(handle, &mut attrs) == 0 {
                    if is_target {
                        open_error = Some(GetLastError());
                    }
                    CloseHandle(handle);
                    continue;
                }
                if attrs.VendorID != CYBERPOWER_VID || attrs.ProductID != SX650U_PID {
                    CloseHandle(handle);
                    continue;
                }
                saw_matching = true;

                let product = read_product_string(handle);
                let mut pp: PHIDP_PREPARSED_DATA = 0;
                if HidD_GetPreparsedData(handle, &mut pp) == 0 {
                    preparsed_error = Some(GetLastError());
                    CloseHandle(handle);
                    continue;
                }
                let mut caps: HIDP_CAPS = std::mem::zeroed();
                let status = HidP_GetCaps(pp, &mut caps);
                if status != HIDP_STATUS_SUCCESS {
                    HidD_FreePreparsedData(pp);
                    CloseHandle(handle);
                    SetupDiDestroyDeviceInfoList(set);
                    return Err(HidError::CapsFailed(status));
                }
                if caps.UsagePage != USAGE_PAGE_POWER_DEVICE || caps.Usage != USAGE_UPS {
                    HidD_FreePreparsedData(pp);
                    CloseHandle(handle);
                    continue;
                }

                let capabilities = Capabilities::detect(pp);
                let info = DeviceInfo {
                    path,
                    vendor_id: attrs.VendorID,
                    product_id: attrs.ProductID,
                    product,
                };
                SetupDiDestroyDeviceInfoList(set);
                return Ok(Self {
                    handle,
                    pp,
                    caps,
                    info,
                    capabilities,
                });
            }

            SetupDiDestroyDeviceInfoList(set);
            if saw_matching {
                if let Some(code) = preparsed_error {
                    Err(HidError::OpenFailed(code))
                } else {
                    Err(HidError::NotUps)
                }
            } else if let Some(code) = open_error {
                Err(HidError::OpenFailed(code))
            } else {
                Err(HidError::NotFound)
            }
        }
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn read(&self) -> Result<Reading, HidError> {
        let mut reading = Reading {
            device: self.info.clone(),
            read_at: SystemTime::now(),
            ac_present: Field::unavailable("not read"),
            on_battery: Field::unavailable("not read"),
            charge_percent: Field::unavailable("not read"),
            runtime_seconds: Field::unavailable("not read"),
            input_voltage: Field::unavailable("not read"),
            output_voltage: Field::unavailable("not read"),
            load_percent: Field::unavailable("not read"),
        };

        match self.read_report(REPORT_STATUS) {
            Ok(report) => {
                if self.capabilities.ac_present {
                    match get_usages(
                        self.pp,
                        USAGE_PAGE_BATTERY_SYSTEM,
                        LINK_PRESENT_STATUS,
                        &report,
                    ) {
                        Ok(usages) => {
                            reading.ac_present = Field::available(
                                usages.contains(&USAGE_AC_PRESENT),
                                source(
                                    REPORT_STATUS,
                                    USAGE_PAGE_BATTERY_SYSTEM,
                                    USAGE_AC_PRESENT,
                                    LINK_PRESENT_STATUS,
                                ),
                            );
                            if self.capabilities.discharging {
                                reading.on_battery = Field::available(
                                    usages.contains(&USAGE_DISCHARGING),
                                    source(
                                        REPORT_STATUS,
                                        USAGE_PAGE_BATTERY_SYSTEM,
                                        USAGE_DISCHARGING,
                                        LINK_PRESENT_STATUS,
                                    ),
                                );
                            } else {
                                reading.on_battery = Field::unavailable(
                                    "HID descriptor does not expose page 0x85 usage 0x45",
                                );
                            }
                        }
                        Err(status) => {
                            let reason = format!("HID parse failed: 0x{status:08X}");
                            reading.ac_present = Field::unavailable(reason.clone());
                            reading.on_battery = Field::unavailable(reason);
                        }
                    }
                } else {
                    reading.ac_present = Field::unavailable(
                        "HID descriptor does not expose page 0x85 usage 0xD0",
                    );
                    reading.on_battery = Field::unavailable(
                        "HID descriptor does not expose page 0x85 usage 0x45",
                    );
                }
            }
            Err(code) if is_disconnect(code) => return Err(HidError::Disconnected(code)),
            Err(code) => {
                let reason = format!("report 0x22 read failed: {code}");
                reading.ac_present = Field::unavailable(reason.clone());
                reading.on_battery = Field::unavailable(reason);
            }
        }

        match self.read_report(REPORT_CHARGE) {
            Ok(report) => {
                if self.capabilities.charge {
                    match get_value(
                        self.pp,
                        USAGE_PAGE_BATTERY_SYSTEM,
                        LINK_POWER_SUMMARY,
                        USAGE_REMAINING_CAPACITY,
                        &report,
                    ) {
                        Ok(raw) => {
                            reading.charge_percent = validate_charge(
                                raw,
                                &source(
                                    REPORT_CHARGE,
                                    USAGE_PAGE_BATTERY_SYSTEM,
                                    USAGE_REMAINING_CAPACITY,
                                    LINK_POWER_SUMMARY,
                                ),
                            )
                        }
                        Err(status) => {
                            reading.charge_percent =
                                Field::unavailable(format!("HID parse failed: 0x{status:08X}"))
                        }
                    }
                } else {
                    reading.charge_percent = Field::unavailable(
                        "HID descriptor does not expose page 0x85 usage 0x66",
                    );
                }
            }
            Err(code) if is_disconnect(code) => return Err(HidError::Disconnected(code)),
            Err(code) => {
                reading.charge_percent =
                    Field::unavailable(format!("report 0x20 read failed: {code}"))
            }
        }

        match self.read_report(REPORT_RUNTIME) {
            Ok(report) => {
                if self.capabilities.runtime {
                    match get_value(
                        self.pp,
                        USAGE_PAGE_BATTERY_SYSTEM,
                        LINK_POWER_SUMMARY,
                        USAGE_RUNTIME_TO_EMPTY,
                        &report,
                    ) {
                        Ok(raw) => {
                            reading.runtime_seconds = validate_runtime(
                                raw,
                                &source(
                                    REPORT_RUNTIME,
                                    USAGE_PAGE_BATTERY_SYSTEM,
                                    USAGE_RUNTIME_TO_EMPTY,
                                    LINK_POWER_SUMMARY,
                                ),
                            )
                        }
                        Err(status) => {
                            reading.runtime_seconds =
                                Field::unavailable(format!("HID parse failed: 0x{status:08X}"))
                        }
                    }
                } else {
                    reading.runtime_seconds = Field::unavailable(
                        "HID descriptor does not expose page 0x85 usage 0x68",
                    );
                }
            }
            Err(code) if is_disconnect(code) => return Err(HidError::Disconnected(code)),
            Err(code) => {
                reading.runtime_seconds =
                    Field::unavailable(format!("report 0x21 read failed: {code}"))
            }
        }

        match self.read_report(REPORT_VOLTAGE) {
            Ok(report) => {
                if self.capabilities.input_voltage {
                    match get_value(
                        self.pp,
                        USAGE_PAGE_POWER_DEVICE,
                        LINK_INPUT,
                        USAGE_VOLTAGE,
                        &report,
                    ) {
                        Ok(raw) => {
                            reading.input_voltage = validate_voltage(
                                raw,
                                &source(
                                    REPORT_VOLTAGE,
                                    USAGE_PAGE_POWER_DEVICE,
                                    USAGE_VOLTAGE,
                                    LINK_INPUT,
                                ),
                            )
                        }
                        Err(status) => {
                            reading.input_voltage =
                                Field::unavailable(format!("HID parse failed: 0x{status:08X}"))
                        }
                    }
                } else {
                    reading.input_voltage = Field::unavailable(
                        "HID descriptor does not expose input voltage (page 0x84 usage 0x30)",
                    );
                }

                if self.capabilities.output_voltage {
                    match get_value(
                        self.pp,
                        USAGE_PAGE_POWER_DEVICE,
                        LINK_OUTPUT,
                        USAGE_VOLTAGE,
                        &report,
                    ) {
                        Ok(raw) => {
                            reading.output_voltage = validate_voltage(
                                raw,
                                &source(
                                    REPORT_VOLTAGE,
                                    USAGE_PAGE_POWER_DEVICE,
                                    USAGE_VOLTAGE,
                                    LINK_OUTPUT,
                                ),
                            )
                        }
                        Err(status) => {
                            reading.output_voltage =
                                Field::unavailable(format!("HID parse failed: 0x{status:08X}"))
                        }
                    }
                } else {
                    reading.output_voltage = Field::unavailable(
                        "HID descriptor does not expose output voltage (page 0x84 usage 0x30)",
                    );
                }
            }
            Err(code) if is_disconnect(code) => return Err(HidError::Disconnected(code)),
            Err(code) => {
                let reason = format!("report 0x23 read failed: {code}");
                reading.input_voltage = Field::unavailable(reason.clone());
                reading.output_voltage = Field::unavailable(reason);
            }
        }

        match self.read_report(REPORT_LOAD) {
            Ok(report) => {
                if self.capabilities.load {
                    match get_value(
                        self.pp,
                        USAGE_PAGE_POWER_DEVICE,
                        LINK_OUTPUT,
                        USAGE_PERCENT_LOAD,
                        &report,
                    ) {
                        Ok(raw) => {
                            reading.load_percent = validate_load(
                                raw,
                                &source(
                                    REPORT_LOAD,
                                    USAGE_PAGE_POWER_DEVICE,
                                    USAGE_PERCENT_LOAD,
                                    LINK_OUTPUT,
                                ),
                            )
                        }
                        Err(status) => {
                            reading.load_percent =
                                Field::unavailable(format!("HID parse failed: 0x{status:08X}"))
                        }
                    }
                } else {
                    reading.load_percent = Field::unavailable(
                        "HID descriptor does not expose load (page 0x84 usage 0x35)",
                    );
                }
            }
            Err(code) if is_disconnect(code) => return Err(HidError::Disconnected(code)),
            Err(code) => {
                reading.load_percent =
                    Field::unavailable(format!("report 0x25 read failed: {code}"))
            }
        }

        Ok(reading)
    }

    fn read_report(&self, report_id: u8) -> Result<Vec<u8>, u32> {
        let len = self.caps.InputReportByteLength as usize;
        if len == 0 {
            return Err(87); // ERROR_INVALID_PARAMETER
        }
        let mut buf = vec![0u8; len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetInputReport(
                self.handle,
                buf.as_mut_ptr() as *mut c_void,
                len as u32,
            )
        };
        if ok == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(buf)
    }
}

impl Drop for HidDevice {
    fn drop(&mut self) {
        unsafe {
            if self.pp != 0 {
                HidD_FreePreparsedData(self.pp);
            }
            if self.handle != INVALID_HANDLE_VALUE {
                CloseHandle(self.handle);
            }
        }
    }
}

fn has_value_cap(pp: PHIDP_PREPARSED_DATA, page: u16, link: u16, usage: u16) -> bool {
    let mut caps: HIDP_VALUE_CAPS = unsafe { std::mem::zeroed() };
    let mut len: u16 = 1;
    let status = unsafe {
        HidP_GetSpecificValueCaps(
            HidP_Input,
            page,
            link,
            usage,
            &mut caps,
            &mut len,
            pp,
        )
    };
    status == HIDP_STATUS_SUCCESS && len == 1
}

fn has_button_cap(pp: PHIDP_PREPARSED_DATA, page: u16, link: u16, usage: u16) -> bool {
    let mut caps: HIDP_BUTTON_CAPS = unsafe { std::mem::zeroed() };
    let mut len: u16 = 1;
    let status = unsafe {
        HidP_GetSpecificButtonCaps(
            HidP_Input,
            page,
            link,
            usage,
            &mut caps,
            &mut len,
            pp,
        )
    };
    status == HIDP_STATUS_SUCCESS && len == 1
}

fn get_usages(
    pp: PHIDP_PREPARSED_DATA,
    page: u16,
    link: u16,
    report: &[u8],
) -> Result<Vec<u16>, NTSTATUS> {
    let mut list = [0u16; 256];
    let mut len: u32 = list.len() as u32;
    let status = unsafe {
        HidP_GetUsages(
            HidP_Input,
            page,
            link,
            list.as_mut_ptr(),
            &mut len,
            pp,
            report.as_ptr() as *mut u8,
            report.len() as u32,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return Err(status);
    }
    Ok(list[..len as usize].to_vec())
}

fn get_value(
    pp: PHIDP_PREPARSED_DATA,
    page: u16,
    link: u16,
    usage: u16,
    report: &[u8],
) -> Result<u32, NTSTATUS> {
    let mut value: u32 = 0;
    let status = unsafe {
        HidP_GetUsageValue(
            HidP_Input,
            page,
            link,
            usage,
            &mut value,
            pp,
            report.as_ptr() as *mut u8,
            report.len() as u32,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return Err(status);
    }
    Ok(value)
}

fn source(report_id: u8, page: u16, usage: u16, link: u16) -> String {
    format!(
        "HID report 0x{report_id:02X}, page 0x{page:02X} usage 0x{usage:02X}, link collection {link}"
    )
}

fn is_disconnect(code: u32) -> bool {
    matches!(code, 2 | 6 | 31 | 433 | 1167)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn read_wide_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

fn read_product_string(handle: HANDLE) -> String {
    let mut buf = [0u16; 256];
    let ok = unsafe {
        HidD_GetProductString(
            handle,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 2) as u32,
        )
    };
    if ok == 0 {
        return "unknown".to_string();
    }
    unsafe { read_wide_string(buf.as_ptr()) }
}
