//! 64-bit HKLM policy view, matching packages/shared/src/managedPolicyFile.ts
//! in pingdotgg/t3code. Never expand registry strings or open a user hive.
use super::*;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{Foundation::*, System::Registry::*};

const KEY: &str = r"SOFTWARE\Policies\T3Tools\T3Code";
pub(super) const LABEL: &str = r"HKLM\SOFTWARE\Policies\T3Tools\T3Code";
pub(super) const FILE_PATH: &str = r"C:\Program Files\T3Code\policy.json";
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
type Result<T> = std::result::Result<T, Read<Policy>>;

fn check(code: u32) -> Result<()> {
    match code {
        ERROR_SUCCESS => Ok(()),
        ERROR_UNSUPPORTED_TYPE => Err(invalid("unexpected registry policy value type")),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Err(Read::Absent),
        _ => Err(Read::Unreadable(format!("registry error {code}"))),
    }
}
fn invalid(reason: &str) -> Read<Policy> {
    Read::Invalid {
        reason: reason.into(),
        attempted_telemetry_off: false,
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn open(parent: HKEY, name: &str) -> Result<Key> {
    let mut key = null_mut();
    check(unsafe {
        RegOpenKeyExW(
            parent,
            wide(name).as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | KEY_WOW64_64KEY,
            &mut key,
        )
    })?;
    Ok(Key(key))
}

impl Key {
    fn info(&self) -> Result<(u32, u32, u64)> {
        let (mut subkeys, mut values, mut time) = (0, 0, FILETIME::default());
        check(unsafe {
            RegQueryInfoKeyW(
                self.0,
                null_mut(),
                null_mut(),
                null(),
                &mut subkeys,
                null_mut(),
                null_mut(),
                &mut values,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut time,
            )
        })?;
        Ok((
            subkeys,
            values,
            (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime),
        ))
    }
    fn name(&self, i: u32, subkey: bool) -> Result<String> {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        check(unsafe {
            if subkey {
                RegEnumKeyExW(
                    self.0,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            } else {
                RegEnumValueW(
                    self.0,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            }
        })?;
        String::from_utf16(&buf[..len as usize]).map_err(|_| invalid("invalid registry name"))
    }
    fn value(&self, name: &str, flag: u32) -> Result<Vec<u8>> {
        let name = wide(name);
        let mut len = 0;
        let flags = flag | RRF_NOEXPAND;
        let get = |buf, len| unsafe {
            RegGetValueW(self.0, null(), name.as_ptr(), flags, null_mut(), buf, len)
        };
        check(get(null_mut(), &mut len))?;
        if len > 256 * 1024 {
            return Err(invalid("registry policy exceeds size limit"));
        }
        let mut data = vec![0; len as usize];
        check(get(data.as_mut_ptr().cast(), &mut len))?;
        data.truncate(len as usize);
        Ok(data)
    }
    fn string(&self, name: &str) -> Result<String> {
        let bytes = self.value(name, RRF_RT_REG_SZ)?;
        let units: Vec<_> = bytes
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        String::from_utf16(units.strip_suffix(&[0]).unwrap_or(&units))
            .map_err(|_| invalid("invalid registry string"))
    }
    fn flag(&self, name: &str) -> Result<bool> {
        match self.value(name, RRF_RT_REG_DWORD)?.as_slice() {
            [0, 0, 0, 0] => Ok(false),
            [1, 0, 0, 0] => Ok(true),
            _ => Err(invalid("expected registry DWORD 0 or 1")),
        }
    }
}

// Poll only the last-write time and counts for the root and the two documented child keys.
pub(super) fn fingerprint() -> Vec<Option<(u64, u64, i128, u64)>> {
    [
        KEY.to_owned(),
        format!(r"{KEY}\Clients"),
        format!(r"{KEY}\AllowedDrivers"),
    ]
    .iter()
    .map(|s| {
        let (k, v, t) = open(HKEY_LOCAL_MACHINE, s).ok()?.info().ok()?;
        Some((k.into(), v.into(), t.into(), 0))
    })
    .collect()
}

fn load() -> Result<Read<Policy>> {
    let root = open(HKEY_LOCAL_MACHINE, KEY)?;
    let (keys, values, mut time) = root.info()?;
    if keys > 2 || values > 32 {
        return Err(invalid("unexpected registry policy fields"));
    }
    let mut doc = json!({"schemaVersion":1});
    let mut json_policy = None;
    let mut has_template = false;
    let mut disabled = Vec::new();
    for i in 0..values {
        let name = root.name(i, false)?;
        if name.eq_ignore_ascii_case("policy") {
            json_policy = Some(root.string(&name)?);
            continue;
        }
        has_template = true;
        let field = name.to_ascii_lowercase();
        let (target, v) = match field.as_str() {
            "organization" | "supporturl" | "settings" | "maxruntimemode" | "updatesmode"
            | "updatesfeedurl" | "providerinstances" => {
                let s = root.string(&name)?;
                if s.is_empty() {
                    continue;
                }
                match field.as_str() {
                    "organization" => (&mut doc["organization"], json!(s)),
                    "supporturl" => (&mut doc["supportUrl"], json!(s)),
                    "maxruntimemode" => (&mut doc["limits"]["maxRuntimeMode"], json!(s)),
                    "updatesmode" => (&mut doc["limits"]["updates"]["mode"], json!(s)),
                    "updatesfeedurl" => (&mut doc["limits"]["updates"]["feedUrl"], json!(s)),
                    _ => {
                        let v = serde_json::from_str(&s)
                            .map_err(|_| invalid("invalid Group Policy JSON"))?;
                        (
                            if field == "settings" {
                                &mut doc["settings"]
                            } else {
                                &mut doc["limits"]["providers"]["instances"]
                            },
                            v,
                        )
                    }
                }
            }
            "updates" | "clients" | "alloweddrivers" => {
                if !root.flag(&name)? {
                    disabled.push(field);
                } else if field == "clients" {
                    doc["limits"]["clients"] = json!([]);
                } else if field == "alloweddrivers" {
                    doc["limits"]["providers"]["allowedDrivers"] = json!([]);
                }
                continue;
            }
            _ => {
                let key = [
                    "telemetry",
                    "connect",
                    "webhookTasks",
                    "browserCookieImport",
                    "previewTunnel",
                    "worktreeLayoutCommands",
                    "allowNightly",
                ]
                .into_iter()
                .find(|key| key.eq_ignore_ascii_case(&name))
                .ok_or_else(|| invalid("unknown Group Policy value"))?;
                let v = json!(root.flag(&name)?);
                (
                    if key == "allowNightly" {
                        &mut doc["limits"]["updates"][key]
                    } else {
                        &mut doc["limits"][key]
                    },
                    v,
                )
            }
        };
        *target = v;
    }
    for i in 0..keys {
        let name = root.name(i, true)?;
        let child = open(root.0, &name)?;
        let (subs, count, t) = child.info()?;
        time = time.max(t);
        if subs != 0 || count > 256 {
            return Err(invalid("unexpected Group Policy subkeys"));
        }
        if json_policy.is_some() && count == 0 {
            continue;
        }
        let field = name.to_ascii_lowercase();
        if field != "clients" && field != "alloweddrivers" {
            return Err(invalid("unknown Group Policy subkey"));
        }
        if count == 0 {
            continue;
        }
        has_template = true;
        let mut list = Vec::new();
        for idx in 0..count {
            let n = child.name(idx, false)?;
            if child.flag(&n)? {
                list.push(n);
            }
        }
        if field == "clients" {
            doc["limits"]["clients"] = json!(list);
        } else {
            doc["limits"]["providers"]["allowedDrivers"] = json!(list);
        }
    }
    for field in disabled {
        let (parent, key) = match field.as_str() {
            "updates" => ("/limits", "updates"),
            "clients" => ("/limits", "clients"),
            _ => ("/limits/providers", "allowedDrivers"),
        };
        if let Some(obj) = doc.pointer_mut(parent).and_then(|v| v.as_object_mut()) {
            obj.remove(key);
        }
    }
    for (parent, key) in [("/limits", "providers"), ("", "limits")] {
        if let Some(obj) = doc.pointer_mut(parent).and_then(|v| v.as_object_mut())
            && obj
                .get(key)
                .and_then(|v| v.as_object())
                .is_some_and(|o| o.is_empty())
        {
            obj.remove(key);
        }
    }
    let raw = if let Some(s) = json_policy {
        if has_template {
            return Err(invalid("both Policy and Group Policy settings exist"));
        }
        s
    } else if doc.as_object().unwrap().len() == 1 {
        return Ok(Read::Absent);
    } else {
        doc.to_string()
    };
    let stamp = Stamp {
        modified_ms: time as f64 / 10_000.0 - 11_644_473_600_000.0,
        len: raw.len() as u64,
    };
    Ok(gather::parse_policy(&raw, stamp))
}

pub(super) fn read() -> Read<Policy> {
    load().unwrap_or_else(|err| err)
}
