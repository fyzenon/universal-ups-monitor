use std::collections::HashMap;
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
    CloseHandle, GetLastError, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::model::{
    validate_charge, validate_load, validate_runtime, validate_voltage, DeviceInfo, Field, Reading,
};

const HIDP_STATUS_SUCCESS: NTSTATUS = 0x0011_0000;
const USAGE_PAGE_POWER_DEVICE: u16 = 0x84;
const USAGE_PAGE_BATTERY_SYSTEM: u16 = 0x85;
const USAGE_UPS: u16 = 0x04;
const USAGE_INPUT: u16 = 0x1A;
const USAGE_OUTPUT: u16 = 0x1C;
const USAGE_VOLTAGE: u16 = 0x30;
const USAGE_PERCENT_LOAD: u16 = 0x35;
const USAGE_DISCHARGING: u16 = 0x45;
const USAGE_ABSOLUTE_STATE_OF_CHARGE: u16 = 0x64;
const USAGE_RELATIVE_STATE_OF_CHARGE: u16 = 0x65;
const USAGE_REMAINING_CAPACITY: u16 = 0x66;
const USAGE_RUNTIME_TO_EMPTY: u16 = 0x68;
const USAGE_AVERAGE_TIME_TO_EMPTY: u16 = 0x69;
const USAGE_AC_PRESENT: u16 = 0xD0;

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
                "no HID UPS found (usage page 0x84 usage 0x04)"
            ),
            Self::OpenFailed(code) => write!(f, "cannot open HID device (Windows error {code})"),
            Self::NotUps => write!(
                f,
                "HID UPS found but it exposes no standard power fields"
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

/// One HID field: the report ID, the link collection, and the usage.
#[derive(Debug, Clone, Copy)]
struct FieldCaps {
    report_id: u8,
    link_collection: u16,
    link_usage_page: u16,
    link_usage: u16,
    usage_page: u16,
    usage: u16,
    inferred: bool,
}

/// The standard fields found in the UPS report descriptor.
#[derive(Debug, Clone, Copy, Default)]
struct FieldMap {
    ac_present: Option<FieldCaps>,
    discharging: Option<FieldCaps>,
    charge: Option<FieldCaps>,
    runtime: Option<FieldCaps>,
    input_voltage: Option<FieldCaps>,
    output_voltage: Option<FieldCaps>,
    load: Option<FieldCaps>,
}

impl FieldMap {
    fn detect(pp: PHIDP_PREPARSED_DATA) -> Self {
        let voltages = find_value_caps(pp, USAGE_PAGE_POWER_DEVICE, USAGE_VOLTAGE);
        let input_voltage = voltages
            .iter()
            .find(|c| {
                c.link_usage_page == USAGE_PAGE_POWER_DEVICE && c.link_usage == USAGE_INPUT
            })
            .copied()
            .or_else(|| {
                voltages.first().copied().map(|mut c| {
                    c.inferred = true;
                    c
                })
            });
        let output_voltage = voltages
            .iter()
            .find(|c| {
                c.link_usage_page == USAGE_PAGE_POWER_DEVICE && c.link_usage == USAGE_OUTPUT
            })
            .copied()
            .or_else(|| {
                voltages.get(1).copied().map(|mut c| {
                    c.inferred = true;
                    c
                })
            });

        let loads = find_value_caps(pp, USAGE_PAGE_POWER_DEVICE, USAGE_PERCENT_LOAD);
        let load = loads
            .iter()
            .find(|c| {
                c.link_usage_page == USAGE_PAGE_POWER_DEVICE && c.link_usage == USAGE_OUTPUT
            })
            .copied()
            .or_else(|| {
                loads.first().copied().map(|mut c| {
                    c.inferred = true;
                    c
                })
            });

        Self {
            ac_present: find_button_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_AC_PRESENT),
            discharging: find_button_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_DISCHARGING),
            charge: find_value_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_REMAINING_CAPACITY)
                .or_else(|| {
                    find_value_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_RELATIVE_STATE_OF_CHARGE)
                })
                .or_else(|| {
                    find_value_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_ABSOLUTE_STATE_OF_CHARGE)
                }),
            runtime: find_value_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_RUNTIME_TO_EMPTY)
                .or_else(|| {
                    find_value_cap(pp, USAGE_PAGE_BATTERY_SYSTEM, USAGE_AVERAGE_TIME_TO_EMPTY)
                }),
            input_voltage,
            output_voltage,
            load,
        }
    }

    fn is_empty(&self) -> bool {
        self.ac_present.is_none()
            && self.discharging.is_none()
            && self.charge.is_none()
            && self.runtime.is_none()
            && self.input_voltage.is_none()
            && self.output_voltage.is_none()
            && self.load.is_none()
    }
}

/// Input reports read during one poll, keyed by report ID.
type ReportCache = HashMap<u8, Result<Vec<u8>, u32>>;

pub struct HidDevice {
    handle: HANDLE,
    pp: PHIDP_PREPARSED_DATA,
    caps: HIDP_CAPS,
    info: DeviceInfo,
    fields: FieldMap,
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
            let mut caps_error: Option<NTSTATUS> = None;
            let mut saw_ups = false;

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
                let path_wide = to_wide(&path);
                let handle = CreateFileW(
                    path_wide.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    open_error = Some(GetLastError());
                    continue;
                }

                let mut attrs: HIDD_ATTRIBUTES = std::mem::zeroed();
                attrs.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
                if HidD_GetAttributes(handle, &mut attrs) == 0 {
                    open_error = Some(GetLastError());
                    CloseHandle(handle);
                    continue;
                }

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
                    caps_error = Some(status);
                    HidD_FreePreparsedData(pp);
                    CloseHandle(handle);
                    continue;
                }
                if caps.UsagePage != USAGE_PAGE_POWER_DEVICE || caps.Usage != USAGE_UPS {
                    HidD_FreePreparsedData(pp);
                    CloseHandle(handle);
                    continue;
                }
                saw_ups = true;

                let fields = FieldMap::detect(pp);
                if fields.is_empty() {
                    HidD_FreePreparsedData(pp);
                    CloseHandle(handle);
                    continue;
                }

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
                    fields,
                });
            }

            SetupDiDestroyDeviceInfoList(set);
            if saw_ups {
                if let Some(code) = preparsed_error {
                    Err(HidError::OpenFailed(code))
                } else {
                    Err(HidError::NotUps)
                }
            } else if let Some(status) = caps_error {
                Err(HidError::CapsFailed(status))
            } else if let Some(code) = preparsed_error {
                Err(HidError::OpenFailed(code))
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
        // Several fields can share one report ID. Read each report once per
        // poll so one snapshot needs fewer HID requests and allocations.
        let mut reports = ReportCache::new();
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

        if let Some(caps) = self.fields.ac_present {
            reading.ac_present = self.read_button_field(caps, &mut reports)?;
        } else {
            reading.ac_present =
                Field::unavailable("HID descriptor does not expose page 0x85 usage 0xD0");
        }

        if let Some(caps) = self.fields.discharging {
            reading.on_battery = self.read_button_field(caps, &mut reports)?;
        } else if let Some(ac) = reading.ac_present.value() {
            reading.on_battery = Field::available(!ac, "derived from AC present");
        } else {
            reading.on_battery =
                Field::unavailable("HID descriptor does not expose page 0x85 usage 0x45");
        }

        if let Some(caps) = self.fields.charge {
            reading.charge_percent = self.read_value_field(caps, validate_charge, &mut reports)?;
        } else {
            reading.charge_percent = Field::unavailable(
                "HID descriptor does not expose a standard charge usage (0x85/0x66, 0x65, or 0x64)",
            );
        }

        if let Some(caps) = self.fields.runtime {
            reading.runtime_seconds = self.read_value_field(caps, validate_runtime, &mut reports)?;
        } else {
            reading.runtime_seconds = Field::unavailable(
                "HID descriptor does not expose a standard runtime usage (0x85/0x68 or 0x69)",
            );
        }

        if let Some(caps) = self.fields.input_voltage {
            reading.input_voltage = self.read_value_field(caps, validate_voltage, &mut reports)?;
        } else {
            reading.input_voltage = Field::unavailable(
                "HID descriptor does not expose input voltage (0x84/0x30 in Input)",
            );
        }

        if let Some(caps) = self.fields.output_voltage {
            reading.output_voltage = self.read_value_field(caps, validate_voltage, &mut reports)?;
        } else {
            reading.output_voltage = Field::unavailable(
                "HID descriptor does not expose output voltage (0x84/0x30 in Output)",
            );
        }

        if let Some(caps) = self.fields.load {
            reading.load_percent = self.read_value_field(caps, validate_load, &mut reports)?;
        } else {
            reading.load_percent =
                Field::unavailable("HID descriptor does not expose load (0x84/0x35)");
        }

        Ok(reading)
    }

    fn read_button_field(
        &self,
        caps: FieldCaps,
        reports: &mut ReportCache,
    ) -> Result<Field<bool>, HidError> {
        let result = reports
            .entry(caps.report_id)
            .or_insert_with(|| self.read_report(caps.report_id));
        match result {
            Ok(report) => match get_usages(
                self.pp,
                caps.usage_page,
                caps.link_collection,
                report.as_slice(),
            ) {
                Ok(usages) => Ok(Field::available(usages.contains(&caps.usage), source(caps))),
                Err(status) => Ok(Field::unavailable(format!(
                    "HID parse failed: 0x{status:08X}"
                ))),
            },
            Err(code) if is_disconnect(*code) => Err(HidError::Disconnected(*code)),
            Err(code) => Ok(Field::unavailable(format!(
                "report 0x{:02X} read failed: {code}",
                caps.report_id
            ))),
        }
    }

    fn read_value_field<T: Copy>(
        &self,
        caps: FieldCaps,
        validate: impl Fn(u32, &str) -> Field<T>,
        reports: &mut ReportCache,
    ) -> Result<Field<T>, HidError> {
        let result = reports
            .entry(caps.report_id)
            .or_insert_with(|| self.read_report(caps.report_id));
        match result {
            Ok(report) => match get_value(
                self.pp,
                caps.usage_page,
                caps.link_collection,
                caps.usage,
                report.as_slice(),
            ) {
                Ok(raw) => Ok(validate(raw, &source(caps))),
                Err(status) => Ok(Field::unavailable(format!(
                    "HID parse failed: 0x{status:08X}"
                ))),
            },
            Err(code) if is_disconnect(*code) => Err(HidError::Disconnected(*code)),
            Err(code) => Ok(Field::unavailable(format!(
                "report 0x{:02X} read failed: {code}",
                caps.report_id
            ))),
        }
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

fn find_value_caps(pp: PHIDP_PREPARSED_DATA, page: u16, usage: u16) -> Vec<FieldCaps> {
    let mut caps = [HIDP_VALUE_CAPS::default(); 32];
    let mut len: u16 = caps.len() as u16;
    let status = unsafe {
        HidP_GetSpecificValueCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut len, pp)
    };
    if status != HIDP_STATUS_SUCCESS {
        return Vec::new();
    }
    caps[..len as usize]
        .iter()
        .map(|c| FieldCaps {
            report_id: c.ReportID,
            link_collection: c.LinkCollection,
            link_usage_page: c.LinkUsagePage,
            link_usage: c.LinkUsage,
            usage_page: page,
            usage,
            inferred: false,
        })
        .collect()
}

fn find_value_cap(pp: PHIDP_PREPARSED_DATA, page: u16, usage: u16) -> Option<FieldCaps> {
    find_value_caps(pp, page, usage).into_iter().next()
}

fn find_button_cap(pp: PHIDP_PREPARSED_DATA, page: u16, usage: u16) -> Option<FieldCaps> {
    let mut caps = [HIDP_BUTTON_CAPS::default(); 16];
    let mut len: u16 = caps.len() as u16;
    let status = unsafe {
        HidP_GetSpecificButtonCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut len, pp)
    };
    if status != HIDP_STATUS_SUCCESS || len == 0 {
        return None;
    }
    let c = &caps[0];
    Some(FieldCaps {
        report_id: c.ReportID,
        link_collection: c.LinkCollection,
        link_usage_page: c.LinkUsagePage,
        link_usage: c.LinkUsage,
        usage_page: page,
        usage,
        inferred: false,
    })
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

fn source(caps: FieldCaps) -> String {
    let mut source = format!(
        "HID report 0x{:02X}, page 0x{:02X} usage 0x{:02X}, link collection {}",
        caps.report_id, caps.usage_page, caps.usage, caps.link_collection
    );
    if caps.inferred {
        source.push_str(" (role inferred)");
    }
    source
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
