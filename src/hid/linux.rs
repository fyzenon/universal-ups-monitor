//! Linux USB HID UPS access through hidraw.
//!
//! The kernel exposes each HID interface as `/dev/hidrawN` and its report
//! descriptor under `/sys/class/hidraw/hidrawN/device/report_descriptor`.
//! This backend parses the descriptor itself, finds the top-level UPS
//! collection (usage page 0x84 usage 0x04), and reads the standard power
//! usages from input reports.
//!
//! A normal user usually needs a udev rule to open the hidraw device. The
//! error message shows an example rule when permission is denied.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::model::{
    validate_bool, validate_charge, validate_load, validate_runtime, validate_voltage, DeviceInfo,
    Field, Reading,
};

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

/// A report descriptor can claim large reports. Cap the parser so a broken
/// descriptor cannot make the process allocate an unreasonable amount.
const MAX_REPORT_BITS: usize = 8 * 1024;
const MAX_FIELDS: usize = 4 * 1024;
const MAX_USAGES: usize = 1 * 1024;
const REPORT_DESCRIPTOR_MAX: usize = 4 * 1024;

#[derive(Debug)]
pub enum HidError {
    NotFound,
    OpenFailed(String),
    PermissionDenied(String),
    NotUps,
    ParseFailed(String),
    ReadFailed(String),
    Disconnected(String),
}

impl std::fmt::Display for HidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(
                f,
                "no HID UPS found (usage page 0x84 usage 0x04)"
            ),
            Self::OpenFailed(message) => write!(f, "cannot open HID device: {message}"),
            Self::PermissionDenied(message) => write!(f, "{message}"),
            Self::NotUps => write!(
                f,
                "HID UPS found but it exposes no standard power fields"
            ),
            Self::ParseFailed(message) => {
                write!(f, "cannot parse HID report descriptor: {message}")
            }
            Self::ReadFailed(message) => write!(f, "cannot read HID device: {message}"),
            Self::Disconnected(message) => write!(f, "device disconnected: {message}"),
        }
    }
}

impl std::error::Error for HidError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Usage {
    page: u16,
    id: u16,
}

#[derive(Debug, Clone)]
enum UsageItem {
    One(Usage),
    Range { page: u16, min: u16, max: u16 },
}

#[derive(Debug, Clone)]
struct FieldDesc {
    report_id: u8,
    usage_page: u16,
    usage: u16,
    bit_offset: usize,
    bit_size: usize,
    collections: Vec<Usage>,
}

#[derive(Debug, Clone)]
struct FieldCaps {
    report_id: u8,
    usage_page: u16,
    usage: u16,
    bit_offset: usize,
    bit_size: usize,
    collections: Vec<Usage>,
    inferred: bool,
}

impl FieldCaps {
    fn has_link(&self, page: u16, usage: u16) -> bool {
        self.collections
            .iter()
            .any(|collection| collection.page == page && collection.id == usage)
    }

    fn source(&self) -> String {
        let link = self
            .collections
            .iter()
            .position(|collection| {
                collection.page == USAGE_PAGE_POWER_DEVICE
                    && (collection.id == USAGE_INPUT || collection.id == USAGE_OUTPUT)
            })
            .unwrap_or_else(|| self.collections.len().saturating_sub(1));
        let mut source = format!(
            "HID report 0x{:02X}, page 0x{:02X} usage 0x{:02X}, link collection {}",
            self.report_id, self.usage_page, self.usage, link
        );
        if self.inferred {
            source.push_str(" (role inferred)");
        }
        source
    }
}

impl From<&FieldDesc> for FieldCaps {
    fn from(field: &FieldDesc) -> Self {
        Self {
            report_id: field.report_id,
            usage_page: field.usage_page,
            usage: field.usage,
            bit_offset: field.bit_offset,
            bit_size: field.bit_size,
            collections: field.collections.clone(),
            inferred: false,
        }
    }
}

#[derive(Debug, Default)]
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
    fn detect(parsed: &ParsedDescriptor) -> Self {
        let ups_fields: Vec<&FieldDesc> = parsed
            .fields
            .iter()
            .filter(|field| {
                field
                    .collections
                    .first()
                    .map(|collection| {
                        collection.page == USAGE_PAGE_POWER_DEVICE
                            && collection.id == USAGE_UPS
                    })
                    .unwrap_or(false)
            })
            .collect();

        let find = |page: u16, usage: u16| -> Option<FieldCaps> {
            ups_fields
                .iter()
                .find(|field| field.usage_page == page && field.usage == usage)
                .map(|field| FieldCaps::from(*field))
        };

        let ac_present = find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_AC_PRESENT);
        let discharging = find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_DISCHARGING);
        let charge = find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_REMAINING_CAPACITY)
            .or_else(|| find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_RELATIVE_STATE_OF_CHARGE))
            .or_else(|| find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_ABSOLUTE_STATE_OF_CHARGE));
        let runtime = find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_RUNTIME_TO_EMPTY)
            .or_else(|| find(USAGE_PAGE_BATTERY_SYSTEM, USAGE_AVERAGE_TIME_TO_EMPTY));

        let voltages: Vec<FieldCaps> = ups_fields
            .iter()
            .filter(|field| {
                field.usage_page == USAGE_PAGE_POWER_DEVICE && field.usage == USAGE_VOLTAGE
            })
            .map(|field| FieldCaps::from(*field))
            .collect();
        let input_voltage = voltages
            .iter()
            .find(|field| field.has_link(USAGE_PAGE_POWER_DEVICE, USAGE_INPUT))
            .cloned()
            .or_else(|| {
                voltages.first().cloned().map(|mut field| {
                    field.inferred = true;
                    field
                })
            });
        let output_voltage = voltages
            .iter()
            .find(|field| field.has_link(USAGE_PAGE_POWER_DEVICE, USAGE_OUTPUT))
            .cloned()
            .or_else(|| {
                voltages.get(1).cloned().map(|mut field| {
                    field.inferred = true;
                    field
                })
            });

        let loads: Vec<FieldCaps> = ups_fields
            .iter()
            .filter(|field| {
                field.usage_page == USAGE_PAGE_POWER_DEVICE
                    && field.usage == USAGE_PERCENT_LOAD
            })
            .map(|field| FieldCaps::from(*field))
            .collect();
        let load = loads
            .iter()
            .find(|field| field.has_link(USAGE_PAGE_POWER_DEVICE, USAGE_OUTPUT))
            .cloned()
            .or_else(|| {
                loads.first().cloned().map(|mut field| {
                    field.inferred = true;
                    field
                })
            });

        Self {
            ac_present,
            discharging,
            charge,
            runtime,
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

    fn report_ids(&self) -> Vec<u8> {
        let mut ids = Vec::new();
        for field in [
            self.ac_present.as_ref(),
            self.discharging.as_ref(),
            self.charge.as_ref(),
            self.runtime.as_ref(),
            self.input_voltage.as_ref(),
            self.output_voltage.as_ref(),
            self.load.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !ids.contains(&field.report_id) {
                ids.push(field.report_id);
            }
        }
        ids.sort_unstable();
        ids
    }
}

#[derive(Debug)]
struct ParsedDescriptor {
    saw_ups: bool,
    uses_report_ids: bool,
    fields: Vec<FieldDesc>,
    report_bits: HashMap<u8, usize>,
}

#[derive(Debug, Clone)]
struct GlobalState {
    usage_page: u16,
    report_size: usize,
    report_count: usize,
    report_id: u8,
}

impl Default for GlobalState {
    fn default() -> Self {
        Self {
            usage_page: 0,
            report_size: 0,
            report_count: 0,
            report_id: 0,
        }
    }
}

#[derive(Debug, Default)]
struct LocalState {
    usages: Vec<UsageItem>,
    pending_min: Option<Usage>,
}

pub struct HidDevice {
    file: File,
    info: DeviceInfo,
    fields: FieldMap,
    report_bits: HashMap<u8, usize>,
    uses_report_ids: bool,
    max_report_len: usize,
    use_ioctl: AtomicBool,
}

impl HidDevice {
    pub fn open() -> Result<Self, HidError> {
        let entries = std::fs::read_dir("/sys/class/hidraw").map_err(|_| HidError::NotFound)?;
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        paths.sort();

        let mut saw_ups = false;
        let mut last_error: Option<HidError> = None;
        let mut last_ups_error: Option<HidError> = None;

        for sysfs_path in paths {
            let name = match sysfs_path.file_name().and_then(|name| name.to_str()) {
                Some(name) if name.starts_with("hidraw") => name.to_string(),
                _ => continue,
            };
            let device_path = PathBuf::from("/dev").join(&name);

            let uevent = match std::fs::read_to_string(sysfs_path.join("device").join("uevent")) {
                Ok(text) => text,
                Err(error) => {
                    last_error = Some(HidError::OpenFailed(format!(
                        "cannot read {}: {error}",
                        sysfs_path.join("device").join("uevent").display()
                    )));
                    continue;
                }
            };
            let (product, vendor_id, product_id) = parse_uevent(&uevent);

            let descriptor =
                match std::fs::read(sysfs_path.join("device").join("report_descriptor")) {
                    Ok(bytes) => bytes,
                    Err(_) => match read_descriptor_from_device(&device_path, vendor_id, product_id)
                    {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            last_error = Some(error);
                            continue;
                        }
                    },
                };

            let parsed = match parse_descriptor(&descriptor) {
                Ok(parsed) => parsed,
                Err(error) => {
                    last_error = Some(HidError::ParseFailed(format!("{name}: {error}")));
                    continue;
                }
            };
            if !parsed.saw_ups {
                continue;
            }
            saw_ups = true;

            let fields = FieldMap::detect(&parsed);
            if fields.is_empty() {
                last_ups_error = Some(HidError::NotUps);
                continue;
            }

            let file = match open_raw(&device_path, true, vendor_id, product_id) {
                Ok(file) => file,
                Err(error) => {
                    last_ups_error = Some(error);
                    continue;
                }
            };

            let max_bits = parsed.report_bits.values().copied().max().unwrap_or(0);
            let max_report_len = ((max_bits + 7) / 8
                + if parsed.uses_report_ids { 1 } else { 0 })
            .max(64);
            let report_bits = parsed.report_bits;
            let uses_report_ids = parsed.uses_report_ids;

            return Ok(Self {
                file,
                info: DeviceInfo {
                    path: device_path.display().to_string(),
                    vendor_id,
                    product_id,
                    product,
                },
                fields,
                report_bits,
                uses_report_ids,
                max_report_len,
                use_ioctl: AtomicBool::new(true),
            });
        }

        if !saw_ups {
            if let Some(error) = last_error {
                return Err(error);
            }
            return Err(HidError::NotFound);
        }
        Err(last_ups_error
            .or(last_error)
            .unwrap_or(HidError::NotUps))
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn read(&self) -> Result<Reading, HidError> {
        let mut cache: HashMap<u8, Vec<u8>> = HashMap::new();
        let mut reports: HashMap<u8, Vec<u8>> = HashMap::new();
        for report_id in self.fields.report_ids() {
            if let Some(report) = self.fetch_report(report_id, &mut cache)? {
                reports.insert(report_id, report);
            }
        }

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

        if let Some(caps) = self.fields.ac_present.as_ref() {
            reading.ac_present = self.read_field(caps, &reports, validate_bool);
        } else {
            reading.ac_present =
                Field::unavailable("HID descriptor does not expose page 0x85 usage 0xD0");
        }

        if let Some(caps) = self.fields.discharging.as_ref() {
            reading.on_battery = self.read_field(caps, &reports, validate_bool);
        } else if let Some(ac) = reading.ac_present.value() {
            reading.on_battery = Field::available(!ac, "derived from AC present");
        } else {
            reading.on_battery =
                Field::unavailable("HID descriptor does not expose page 0x85 usage 0x45");
        }

        if let Some(caps) = self.fields.charge.as_ref() {
            reading.charge_percent = self.read_field(caps, &reports, validate_charge);
        } else {
            reading.charge_percent = Field::unavailable(
                "HID descriptor does not expose a standard charge usage (0x85/0x66, 0x65, or 0x64)",
            );
        }

        if let Some(caps) = self.fields.runtime.as_ref() {
            reading.runtime_seconds = self.read_field(caps, &reports, validate_runtime);
        } else {
            reading.runtime_seconds = Field::unavailable(
                "HID descriptor does not expose a standard runtime usage (0x85/0x68 or 0x69)",
            );
        }

        if let Some(caps) = self.fields.input_voltage.as_ref() {
            reading.input_voltage = self.read_field(caps, &reports, validate_voltage);
        } else {
            reading.input_voltage = Field::unavailable(
                "HID descriptor does not expose input voltage (0x84/0x30 in Input)",
            );
        }

        if let Some(caps) = self.fields.output_voltage.as_ref() {
            reading.output_voltage = self.read_field(caps, &reports, validate_voltage);
        } else {
            reading.output_voltage = Field::unavailable(
                "HID descriptor does not expose output voltage (0x84/0x30 in Output)",
            );
        }

        if let Some(caps) = self.fields.load.as_ref() {
            reading.load_percent = self.read_field(caps, &reports, validate_load);
        } else {
            reading.load_percent =
                Field::unavailable("HID descriptor does not expose load (0x84/0x35)");
        }

        Ok(reading)
    }

    fn read_field<T: Copy>(
        &self,
        caps: &FieldCaps,
        reports: &HashMap<u8, Vec<u8>>,
        validate: impl Fn(u32, &str) -> Field<T>,
    ) -> Field<T> {
        if caps.bit_size > 32 {
            return Field::unavailable("HID field is wider than 32 bits");
        }
        let Some(report) = reports.get(&caps.report_id) else {
            return Field::unavailable(format!(
                "report 0x{:02X} is not available",
                caps.report_id
            ));
        };
        let Some(raw) = extract_bits(report, caps.bit_offset, caps.bit_size) else {
            return Field::unavailable(format!(
                "report 0x{:02X} is too short for the field",
                caps.report_id
            ));
        };
        validate(raw, &caps.source())
    }

    fn fetch_report(
        &self,
        report_id: u8,
        cache: &mut HashMap<u8, Vec<u8>>,
    ) -> Result<Option<Vec<u8>>, HidError> {
        if let Some(report) = cache.remove(&report_id) {
            return Ok(Some(report));
        }

        if self.use_ioctl.load(Ordering::Relaxed) {
            match self.get_report_ioctl(report_id) {
                Ok(Some(report)) => return Ok(Some(report)),
                Ok(None) => {}
                Err(ReportError::Fallback) => {
                    self.use_ioctl.store(false, Ordering::Relaxed);
                }
                Err(ReportError::Unavailable) => {}
                Err(ReportError::Disconnected(message)) => {
                    return Err(HidError::Disconnected(message));
                }
            }
        }

        self.drain_reports(cache)?;
        Ok(cache.remove(&report_id))
    }

    fn get_report_ioctl(&self, report_id: u8) -> Result<Option<Vec<u8>>, ReportError> {
        let len = self.report_len(report_id);
        let mut buffer = vec![0u8; len];
        if self.uses_report_ids {
            buffer[0] = report_id;
        }

        let request = iocginput(len);
        let result = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                request,
                buffer.as_mut_ptr() as *mut libc::c_void,
            )
        };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            let code = error.raw_os_error().unwrap_or(0);
            if code == libc::EAGAIN {
                return Ok(None);
            }
            if matches!(
                code,
                libc::EINVAL | libc::ENOTTY | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES
            ) {
                return Err(ReportError::Fallback);
            }
            if is_disconnect(code) {
                return Err(ReportError::Disconnected(error.to_string()));
            }
            return Err(ReportError::Unavailable);
        }

        let mut bytes = buffer;
        let read = (result as usize).min(bytes.len());
        bytes.truncate(read);
        if bytes.is_empty() {
            return Ok(None);
        }

        if self.uses_report_ids {
            if bytes[0] == report_id {
                bytes.remove(0);
            } else if bytes.len() != self.report_len(report_id).saturating_sub(1) {
                return Err(ReportError::Unavailable);
            }
        }

        Ok(Some(bytes))
    }

    fn drain_reports(&self, cache: &mut HashMap<u8, Vec<u8>>) -> Result<(), HidError> {
        let mut buffer = vec![0u8; self.max_report_len];
        for _ in 0..64 {
            let result = unsafe {
                libc::read(
                    self.file.as_raw_fd(),
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    buffer.len(),
                )
            };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                let code = error.raw_os_error().unwrap_or(0);
                if code == libc::EAGAIN {
                    break;
                }
                if code == libc::EINTR {
                    continue;
                }
                if is_disconnect(code) {
                    return Err(HidError::Disconnected(error.to_string()));
                }
                return Err(HidError::ReadFailed(format!(
                    "cannot read {}: {error}",
                    self.info.path
                )));
            }
            let read = result as usize;
            if read == 0 {
                break;
            }
            let bytes = buffer[..read].to_vec();
            if self.uses_report_ids {
                if bytes.is_empty() {
                    continue;
                }
                cache.insert(bytes[0], bytes[1..].to_vec());
            } else {
                cache.insert(0, bytes);
            }
        }
        Ok(())
    }

    fn report_len(&self, report_id: u8) -> usize {
        let bits = self.report_bits.get(&report_id).copied().unwrap_or(0);
        let bytes = ((bits + 7) / 8).max(1);
        if self.uses_report_ids {
            bytes + 1
        } else {
            bytes
        }
    }
}

enum ReportError {
    Fallback,
    Unavailable,
    Disconnected(String),
}

fn read_descriptor_from_device(
    path: &Path,
    vendor_id: u16,
    product_id: u16,
) -> Result<Vec<u8>, HidError> {
    let file = open_raw(path, true, vendor_id, product_id)?;
    let fd = file.as_raw_fd();

    let mut size: libc::c_int = 0;
    let result = unsafe { libc::ioctl(fd, HIDIOCGRDESCSIZE, &mut size as *mut libc::c_int) };
    if result < 0 {
        return Err(HidError::ReadFailed(format!(
            "HIDIOCGRDESCSIZE on {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        )));
    }
    if size <= 0 {
        return Err(HidError::ParseFailed(format!(
            "empty report descriptor on {}",
            path.display()
        )));
    }

    let mut descriptor: HidrawReportDescriptor = unsafe { std::mem::zeroed() };
    descriptor.size = (size as usize).min(REPORT_DESCRIPTOR_MAX) as u32;
    let result = unsafe {
        libc::ioctl(
            fd,
            HIDIOCGRDESC,
            &mut descriptor as *mut HidrawReportDescriptor,
        )
    };
    if result < 0 {
        return Err(HidError::ReadFailed(format!(
            "HIDIOCGRDESC on {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        )));
    }

    let len = (descriptor.size as usize).min(REPORT_DESCRIPTOR_MAX);
    if len == 0 {
        return Err(HidError::ParseFailed(format!(
            "empty report descriptor on {}",
            path.display()
        )));
    }
    Ok(descriptor.value[..len].to_vec())
}

fn open_raw(
    path: &Path,
    write: bool,
    vendor_id: u16,
    product_id: u16,
) -> Result<File, HidError> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    match options.open(path) {
        Ok(file) => Ok(file),
        Err(error) if write && error.kind() == ErrorKind::PermissionDenied => {
            let mut read_only = OpenOptions::new();
            read_only
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
            read_only
                .open(path)
                .map_err(|error| open_error(path, &error, vendor_id, product_id))
        }
        Err(error) => Err(open_error(path, &error, vendor_id, product_id)),
    }
}

fn open_error(
    path: &Path,
    error: &std::io::Error,
    vendor_id: u16,
    product_id: u16,
) -> HidError {
    if error.kind() == ErrorKind::PermissionDenied {
        HidError::PermissionDenied(format!(
            "cannot open {}: permission denied. Add a udev rule for this UPS, for example:\n\
             SUBSYSTEM==\"hidraw\", ATTRS{{idVendor}}==\"{vendor_id:04x}\", \
             ATTRS{{idProduct}}==\"{product_id:04x}\", TAG+=\"uaccess\"\n\
             Then run: sudo udevadm control --reload-rules && sudo udevadm trigger",
            path.display()
        ))
    } else {
        HidError::OpenFailed(format!("cannot open {}: {error}", path.display()))
    }
}

fn parse_uevent(text: &str) -> (String, u16, u16) {
    let mut product = "HID UPS".to_string();
    let mut vendor_id = 0u16;
    let mut product_id = 0u16;

    for line in text.lines() {
        if let Some(value) = line.strip_prefix("HID_NAME=") {
            let value = value.trim();
            if !value.is_empty() {
                product = value.to_string();
            }
        } else if let Some(value) = line.strip_prefix("HID_ID=") {
            let mut parts = value.trim().split(':');
            let _bus = parts.next();
            if let (Some(vendor), Some(product_id_text)) = (parts.next(), parts.next()) {
                vendor_id = u16::from_str_radix(vendor, 16).unwrap_or(0);
                product_id = u16::from_str_radix(product_id_text, 16).unwrap_or(0);
            }
        }
    }

    (product, vendor_id, product_id)
}

fn parse_descriptor(data: &[u8]) -> Result<ParsedDescriptor, String> {
    let mut index = 0usize;
    let mut globals = GlobalState::default();
    let mut global_stack: Vec<GlobalState> = Vec::new();
    let mut locals = LocalState::default();
    let mut collections: Vec<Usage> = Vec::new();
    let mut input_bits: HashMap<u8, usize> = HashMap::new();
    let mut fields: Vec<FieldDesc> = Vec::new();
    let mut uses_report_ids = false;
    let mut saw_ups = false;

    while index < data.len() {
        let prefix = data[index];
        if prefix == 0xFE {
            if index + 3 > data.len() {
                return Err("truncated long item".to_string());
            }
            let size = data[index + 1] as usize;
            if index + 3 + size > data.len() {
                return Err("truncated long item".to_string());
            }
            index += 3 + size;
            continue;
        }

        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let item_type = (prefix >> 2) & 0x03;
        let tag = (prefix >> 4) & 0x0F;
        if index + 1 + size > data.len() {
            return Err("truncated short item".to_string());
        }
        let value = read_unsigned(&data[index + 1..index + 1 + size]);
        index += 1 + size;

        match item_type {
            0 => match tag {
                0x8 => {
                    let flags = value as u8;
                    let constant = flags & 0x01 != 0;
                    let variable = flags & 0x02 != 0;
                    let top_ups = collections
                        .first()
                        .map(|collection| {
                            collection.page == USAGE_PAGE_POWER_DEVICE
                                && collection.id == USAGE_UPS
                        })
                        .unwrap_or(false);

                    let start = input_bits
                        .get(&globals.report_id)
                        .copied()
                        .unwrap_or(0);
                    let count = globals.report_count.min(MAX_FIELDS);
                    if !constant
                        && variable
                        && top_ups
                        && !locals.usages.is_empty()
                        && globals.report_size > 0
                        && globals.report_count > 0
                    {
                        let usages = expand_usages(&locals.usages);
                        let mut bit = start;
                        for position in 0..count {
                            if bit >= MAX_REPORT_BITS || fields.len() >= MAX_FIELDS {
                                break;
                            }
                            let usage = usages.get(position).or_else(|| usages.last());
                            if let Some(usage) = usage {
                                fields.push(FieldDesc {
                                    report_id: globals.report_id,
                                    usage_page: usage.page,
                                    usage: usage.id,
                                    bit_offset: bit,
                                    bit_size: globals.report_size,
                                    collections: collections.clone(),
                                });
                            }
                            bit = bit.saturating_add(globals.report_size);
                        }
                    }

                    let total = globals
                        .report_size
                        .saturating_mul(globals.report_count);
                    let next = start.saturating_add(total).min(MAX_REPORT_BITS);
                    input_bits.insert(globals.report_id, next);
                    locals = LocalState::default();
                }
                0x9 | 0xB => {
                    locals = LocalState::default();
                }
                0xA => {
                    let usage = locals.usages.first().and_then(usage_start);
                    if let Some(usage) = usage {
                        if collections.is_empty()
                            && usage.page == USAGE_PAGE_POWER_DEVICE
                            && usage.id == USAGE_UPS
                        {
                            saw_ups = true;
                        }
                        collections.push(usage);
                    } else {
                        collections.push(Usage { page: 0, id: 0 });
                    }
                    locals = LocalState::default();
                }
                0xC => {
                    collections.pop();
                    locals = LocalState::default();
                }
                _ => {
                    locals = LocalState::default();
                }
            },
            1 => match tag {
                0x0 => globals.usage_page = value as u16,
                0x7 => globals.report_size = value as usize,
                0x8 => {
                    globals.report_id = value as u8;
                    if globals.report_id != 0 {
                        uses_report_ids = true;
                    }
                }
                0x9 => globals.report_count = value as usize,
                0xA => global_stack.push(globals.clone()),
                0xB => {
                    if let Some(previous) = global_stack.pop() {
                        globals = previous;
                    }
                }
                _ => {}
            },
            2 => match tag {
                0x0 => locals.usages.push(UsageItem::One(usage_from_value(
                    value,
                    globals.usage_page,
                    size,
                ))),
                0x1 => {
                    locals.pending_min = Some(usage_from_value(value, globals.usage_page, size));
                }
                0x2 => {
                    let maximum = usage_from_value(value, globals.usage_page, size);
                    if let Some(minimum) = locals.pending_min.take() {
                        if maximum.page == minimum.page && maximum.id >= minimum.id {
                            locals.usages.push(UsageItem::Range {
                                page: minimum.page,
                                min: minimum.id,
                                max: maximum.id,
                            });
                        } else {
                            locals.usages.push(UsageItem::One(minimum));
                            locals.usages.push(UsageItem::One(maximum));
                        }
                    } else {
                        locals.usages.push(UsageItem::One(maximum));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    Ok(ParsedDescriptor {
        saw_ups,
        uses_report_ids,
        fields,
        report_bits: input_bits,
    })
}

fn usage_from_value(value: u32, current_page: u16, size: usize) -> Usage {
    if size == 4 {
        Usage {
            page: (value >> 16) as u16,
            id: (value & 0xFFFF) as u16,
        }
    } else {
        Usage {
            page: current_page,
            id: (value & 0xFFFF) as u16,
        }
    }
}

fn usage_start(item: &UsageItem) -> Option<Usage> {
    match item {
        UsageItem::One(usage) => Some(*usage),
        UsageItem::Range { page, min, .. } => Some(Usage {
            page: *page,
            id: *min,
        }),
    }
}

fn expand_usages(items: &[UsageItem]) -> Vec<Usage> {
    let mut usages = Vec::new();
    for item in items {
        if usages.len() >= MAX_USAGES {
            break;
        }
        match item {
            UsageItem::One(usage) => usages.push(*usage),
            UsageItem::Range { page, min, max } => {
                if max >= min {
                    let end = (*max).min((*min).saturating_add(MAX_USAGES as u16));
                    for id in *min..=end {
                        usages.push(Usage { page: *page, id });
                        if usages.len() >= MAX_USAGES {
                            break;
                        }
                    }
                }
            }
        }
    }
    usages
}

fn read_unsigned(bytes: &[u8]) -> u32 {
    let mut value = 0u32;
    for (index, byte) in bytes.iter().enumerate() {
        value |= (*byte as u32) << (index * 8);
    }
    value
}

fn extract_bits(report: &[u8], bit_offset: usize, bit_size: usize) -> Option<u32> {
    if bit_size == 0 || bit_size > 32 {
        return None;
    }
    let end = bit_offset.checked_add(bit_size)?;
    if end > report.len().saturating_mul(8) {
        return None;
    }

    let mut value = 0u32;
    for bit in 0..bit_size {
        let position = bit_offset + bit;
        let byte = report[position / 8];
        let one = (byte >> (position % 8)) & 1;
        value |= (one as u32) << bit;
    }
    Some(value)
}

fn is_disconnect(code: i32) -> bool {
    code == libc::ENODEV || code == libc::ENOENT
}

const fn ioc(direction: u64, type_: u8, number: u8, size: usize) -> libc::c_ulong {
    ((direction << 30)
        | ((size as u64) << 16)
        | ((type_ as u64) << 8)
        | number as u64) as libc::c_ulong
}

const HIDIOCGRDESCSIZE: libc::c_ulong = ioc(2, b'H', 0x01, 4);
const HIDIOCGRDESC: libc::c_ulong = ioc(2, b'H', 0x02, 4 + REPORT_DESCRIPTOR_MAX);

fn iocginput(size: usize) -> libc::c_ulong {
    ioc(3, b'H', 0x0A, size)
}

#[repr(C)]
struct HidrawReportDescriptor {
    size: u32,
    value: [u8; REPORT_DESCRIPTOR_MAX],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ups_descriptor() -> Vec<u8> {
        vec![
            // Power Device / UPS application collection.
            0x05, 0x84, 0x09, 0x04, 0xA1, 0x01,
            // Battery System page, AC present and discharging buttons.
            0x05, 0x85, 0x09, 0xD0, 0x09, 0x45, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01,
            0x95, 0x02, 0x85, 0x22, 0x81, 0x02,
            // Charge in report 0x20.
            0x85, 0x20, 0x75, 0x08, 0x95, 0x01, 0x09, 0x66, 0x25, 0x64, 0x81, 0x02,
            // Runtime in report 0x21.
            0x85, 0x21, 0x09, 0x68, 0x27, 0x80, 0x51, 0x01, 0x00, 0x81, 0x02,
            // Input and output voltage in report 0x23.
            0x85, 0x23, 0x05, 0x84, 0x09, 0x1A, 0xA1, 0x00, 0x75, 0x10, 0x95, 0x01,
            0x09, 0x30, 0x81, 0x02, 0xC0, 0x09, 0x1C, 0xA1, 0x00, 0x09, 0x30, 0x81,
            0x02, 0xC0,
            // Load in report 0x25, in the output link collection.
            0x85, 0x25, 0x09, 0x1C, 0xA1, 0x00, 0x75, 0x08, 0x95, 0x01, 0x09, 0x35,
            0x81, 0x02, 0xC0,
            // End the top-level collection.
            0xC0,
        ]
    }

    #[test]
    fn parses_standard_ups_fields() {
        let parsed = parse_descriptor(&ups_descriptor()).unwrap();
        assert!(parsed.saw_ups);
        assert!(parsed.uses_report_ids);
        assert_eq!(parsed.report_bits.get(&0x23), Some(&32));
        assert_eq!(parsed.report_bits.get(&0x20), Some(&8));

        let fields = FieldMap::detect(&parsed);
        assert!(!fields.is_empty());

        let ac = fields.ac_present.as_ref().unwrap();
        assert_eq!(ac.report_id, 0x22);
        assert_eq!(ac.usage_page, 0x85);
        assert_eq!(ac.usage, 0xD0);
        assert_eq!(ac.bit_offset, 0);
        assert_eq!(ac.bit_size, 1);

        let discharging = fields.discharging.as_ref().unwrap();
        assert_eq!(discharging.bit_offset, 1);

        let charge = fields.charge.as_ref().unwrap();
        assert_eq!(charge.report_id, 0x20);
        assert_eq!(charge.usage, 0x66);

        let runtime = fields.runtime.as_ref().unwrap();
        assert_eq!(runtime.report_id, 0x21);
        assert_eq!(runtime.usage, 0x68);

        let input = fields.input_voltage.as_ref().unwrap();
        assert!(input.has_link(0x84, 0x1A));
        assert!(!input.inferred);
        assert_eq!(input.bit_offset, 0);

        let output = fields.output_voltage.as_ref().unwrap();
        assert!(output.has_link(0x84, 0x1C));
        assert!(!output.inferred);
        assert_eq!(output.bit_offset, 16);

        let load = fields.load.as_ref().unwrap();
        assert!(load.has_link(0x84, 0x1C));
        assert!(!load.inferred);
    }

    #[test]
    fn ignores_non_ups_top_level_collections() {
        let descriptor = [0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0xC0];
        let parsed = parse_descriptor(&descriptor).unwrap();
        assert!(!parsed.saw_ups);
        assert!(parsed.fields.is_empty());
        assert!(FieldMap::detect(&parsed).is_empty());
    }

    #[test]
    fn expands_usage_ranges() {
        let descriptor = [
            0x05, 0x84, 0x09, 0x04, 0xA1, 0x01, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03,
            0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x03, 0x81, 0x02, 0xC0,
        ];
        let parsed = parse_descriptor(&descriptor).unwrap();
        assert_eq!(parsed.fields.len(), 3);
        assert_eq!(parsed.fields[0].usage, 1);
        assert_eq!(parsed.fields[1].usage, 2);
        assert_eq!(parsed.fields[2].usage, 3);
    }

    #[test]
    fn rejects_truncated_descriptor() {
        assert!(parse_descriptor(&[0x05]).is_err());
    }

    #[test]
    fn extracts_little_endian_bits() {
        assert_eq!(extract_bits(&[0b10], 0, 1), Some(0));
        assert_eq!(extract_bits(&[0b10], 1, 1), Some(1));
        assert_eq!(extract_bits(&[0x7B, 0x00], 0, 16), Some(123));
        assert_eq!(extract_bits(&[0x00, 0x7B, 0x00], 8, 16), Some(123));
        assert_eq!(extract_bits(&[0x00], 0, 9), None);
    }
}
