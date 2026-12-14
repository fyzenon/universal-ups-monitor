use std::fmt;
use std::time::SystemTime;

/// A reading is either a real value with its source, or explicitly unavailable.
/// There is no third state and no silent default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field<T> {
    Available { value: T, source: String },
    Unavailable { reason: String },
}

impl<T: Copy> Field<T> {
    pub fn available(value: T, source: impl Into<String>) -> Self {
        Self::Available {
            value,
            source: source.into(),
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    pub fn value(&self) -> Option<T> {
        match self {
            Self::Available { value, .. } => Some(*value),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Available { source, .. } => Some(source),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason),
            Self::Available { .. } => None,
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: String,
}

impl DeviceInfo {
    pub fn unknown(reason: &str) -> Self {
        Self {
            path: String::new(),
            vendor_id: 0,
            product_id: 0,
            product: format!("unavailable ({reason})"),
        }
    }

    pub fn label(&self) -> String {
        if self.vendor_id == 0 {
            self.product.clone()
        } else {
            format!(
                "{} (VID_{:04X} PID_{:04X})",
                self.product, self.vendor_id, self.product_id
            )
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Summary {
    Online,
    OnBattery,
    Unknown,
    Inconsistent,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Online => write!(f, "ONLINE"),
            Self::OnBattery => write!(f, "ON BATTERY"),
            Self::Unknown => write!(f, "UNKNOWN"),
            Self::Inconsistent => write!(f, "INCONSISTENT"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Reading {
    pub device: DeviceInfo,
    pub read_at: SystemTime,
    pub ac_present: Field<bool>,
    pub on_battery: Field<bool>,
    pub charge_percent: Field<u8>,
    pub runtime_seconds: Field<u32>,
    pub input_voltage: Field<u16>,
    pub output_voltage: Field<u16>,
    pub load_percent: Field<u8>,
}

impl Reading {
    pub fn unavailable(device: DeviceInfo, reason: &str) -> Self {
        Self {
            device,
            read_at: SystemTime::now(),
            ac_present: Field::unavailable(reason),
            on_battery: Field::unavailable(reason),
            charge_percent: Field::unavailable(reason),
            runtime_seconds: Field::unavailable(reason),
            input_voltage: Field::unavailable(reason),
            output_voltage: Field::unavailable(reason),
            load_percent: Field::unavailable(reason),
        }
    }

    /// A complete reading has both the AC state and the charge. These are the
    /// two values the shutdown decision depends on.
    pub fn is_complete(&self) -> bool {
        self.ac_present.is_available() && self.charge_percent.is_available()
    }

    pub fn summary(&self) -> Summary {
        match (self.ac_present.value(), self.on_battery.value()) {
            (Some(true), Some(true)) => Summary::Inconsistent,
            (Some(true), _) => Summary::Online,
            (Some(false), _) => Summary::OnBattery,
            (None, _) => Summary::Unknown,
        }
    }
}

pub fn validate_bool(raw: u32, source: &str) -> Field<bool> {
    match raw {
        0 => Field::available(false, source),
        1 => Field::available(true, source),
        _ => Field::unavailable(format!("invalid value {raw} (expected 0 or 1)")),
    }
}

pub fn validate_charge(raw: u32, source: &str) -> Field<u8> {
    if raw <= 100 {
        Field::available(raw as u8, source)
    } else {
        Field::unavailable(format!("invalid value {raw}% (expected 0..100)"))
    }
}

pub fn validate_runtime(raw: u32, source: &str) -> Field<u32> {
    if raw <= 86_400 {
        Field::available(raw, source)
    } else {
        Field::unavailable(format!("invalid value {raw} s (expected 0..86400)"))
    }
}

pub fn validate_voltage(raw: u32, source: &str) -> Field<u16> {
    if raw <= 300 {
        Field::available(raw as u16, source)
    } else {
        Field::unavailable(format!("invalid value {raw} V (expected 0..300)"))
    }
}

pub fn validate_load(raw: u32, source: &str) -> Field<u8> {
    if raw <= 100 {
        Field::available(raw as u8, source)
    } else {
        Field::unavailable(format!("invalid value {raw}% (expected 0..100)"))
    }
}

pub fn format_runtime(seconds: u32) -> String {
    format!("{seconds} s ({:.1} min)", seconds as f64 / 60.0)
}
