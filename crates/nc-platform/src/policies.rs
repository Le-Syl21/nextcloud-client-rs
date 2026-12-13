// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Windows policies of `ConfigFile::getPolicySetting` (v34.0.5): a
//! value under `HKEY_CURRENT_USER\Software\Policies\<vendor>\<app>`, else
//! under `HKEY_LOCAL_MACHINE\…`, read the way `QSettings::NativeFormat`
//! reads it. Other systems have none.

/// A policy value as `QSettings` gives it: `REG_DWORD` and `REG_QWORD` as
/// numbers, `REG_SZ` and `REG_EXPAND_SZ` as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyValue {
    Int(i64),
    Str(String),
}

impl PolicyValue {
    /// `QVariant::toBool()`: a number is true when not zero; a text is
    /// true unless empty, "0" or "false" (any case).
    pub fn to_bool(&self) -> bool {
        match self {
            Self::Int(v) => *v != 0,
            Self::Str(s) => !(s.is_empty() || s == "0" || s.eq_ignore_ascii_case("false")),
        }
    }

    /// `QVariant::toLongLong()`: a text that is not a number gives 0.
    pub fn to_i64(&self) -> i64 {
        match self {
            Self::Int(v) => *v,
            Self::Str(s) => s.trim().parse().unwrap_or(0),
        }
    }
}

/// `getPolicySetting(setting)`: the user policy first, then the machine
/// policy, `None` when neither has the value.
#[cfg(windows)]
pub fn read_policy(vendor: &str, app: &str, setting: &str) -> Option<PolicyValue> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE, Type};
    let path = format!(r"Software\Policies\{vendor}\{app}");
    [CURRENT_USER, LOCAL_MACHINE].into_iter().find_map(|root| {
        let key = root.open(&path).ok()?;
        match key.get_type(setting).ok()? {
            Type::U32 => key
                .get_u32(setting)
                .ok()
                .map(|v| PolicyValue::Int(v.into())),
            Type::U64 => key
                .get_u64(setting)
                .ok()
                .map(|v| PolicyValue::Int(v as i64)),
            Type::String | Type::ExpandString => key.get_string(setting).ok().map(PolicyValue::Str),
            // A type QSettings would not turn into a bool or a number.
            _ => Some(PolicyValue::Str(String::new())),
        }
    })
}

/// No policies outside Windows (`Utility::isWindows()`).
#[cfg(not(windows))]
pub fn read_policy(_vendor: &str, _app: &str, _setting: &str) -> Option<PolicyValue> {
    None
}

#[cfg(test)]
mod tests {
    use super::PolicyValue::{Int, Str};

    #[test]
    fn qvariant_conversions() {
        assert!(Int(1).to_bool());
        assert!(Int(-1).to_bool());
        assert!(!Int(0).to_bool());
        assert!(Str("true".into()).to_bool());
        assert!(Str("1".into()).to_bool());
        assert!(Str("yes".into()).to_bool());
        assert!(!Str("FALSE".into()).to_bool());
        assert!(!Str("0".into()).to_bool());
        assert!(!Str(String::new()).to_bool());
        assert_eq!(Int(300).to_i64(), 300);
        assert_eq!(Str(" 250 ".into()).to_i64(), 250);
        assert_eq!(Str("-1".into()).to_i64(), -1);
        assert_eq!(Str("lots".into()).to_i64(), 0);
    }
}
