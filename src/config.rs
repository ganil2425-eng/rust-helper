#![allow(dead_code)] // Full accessor surface consumed in Phases 2-7

use serde_json::{Map, Value};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::log;
use crate::platform::win32;

pub struct AppConfig {
    primary_path: PathBuf,
    fallback_path: PathBuf,
    data: Map<String, Value>,
    dirty: bool,
}

static CONFIG: OnceLock<Mutex<AppConfig>> = OnceLock::new();

impl AppConfig {
    pub fn global() -> &'static Mutex<AppConfig> {
        CONFIG.get_or_init(|| Mutex::new(Self::load_default()))
    }

    pub fn load_default() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));

        let portable = exe_dir.map(|d| d.join("config.json"));
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("RustHelper")
            .join("config.json");
        let programdata = std::env::var_os("PROGRAMDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            .join("RustHelper")
            .join("config.json");

        let is_system = win32::is_running_as_system();
        let primary_path = match portable {
            Some(ref p) if p.is_file() => p.clone(),
            _ if is_system && programdata.is_file() => programdata.clone(),
            _ => appdata,
        };

        let mut cfg = Self {
            primary_path,
            fallback_path: programdata,
            data: Map::new(),
            dirty: false,
        };

        cfg.load_initial(is_system);
        cfg
    }

    fn load_initial(&mut self, is_system: bool) {
        let primary = self.primary_path.clone();
        let bak = PathBuf::from(format!("{}.bak", primary.display()));
        let fallback = self.fallback_path.clone();

        if self.try_load_file(&primary, is_system)
            || self.try_recover_file(&primary, is_system)
            || self.try_load_file(&bak, is_system)
            || self.try_load_file(&fallback, is_system)
        {
            return;
        }

        if !is_system {
            self.apply_fx506hf_defaults(false);
            let _ = self.flush();
        }
    }

    fn try_load_file(&mut self, path: &Path, is_system: bool) -> bool {
        if !can_safely_read(path, is_system) {
            return false;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return false;
        };
        let cleaned = strip_trailing_commas(&raw);
        match serde_json::from_str::<Map<String, Value>>(&cleaned) {
            Ok(map) => {
                self.data = map;
                log::write_line(&format!("Config loaded from {}", path.display()));
                true
            }
            Err(err) => {
                log::write_line(&format!("Broken config {}: {err}", path.display()));
                false
            }
        }
    }

    fn try_recover_file(&mut self, path: &Path, is_system: bool) -> bool {
        if !can_safely_read(path, is_system) {
            return false;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return false;
        };
        let Some(map) = Self::parse_lenient_or_recover(&raw) else {
            return false;
        };
        let count = map.len();
        self.data = map;
        log::write_line(&format!(
            "Recovered {count} values from broken config {}",
            path.display()
        ));
        true
    }

    pub fn parse_lenient_or_recover(raw: &str) -> Option<Map<String, Value>> {
        let cleaned = strip_trailing_commas(raw);
        if let Ok(map) = serde_json::from_str::<Map<String, Value>>(&cleaned) {
            return Some(map);
        }

        let recovered = recover_scalar_pairs(raw);
        (!recovered.is_empty()).then_some(recovered)
    }

    pub fn get_i64(&self, key: &str, default: i64) -> i64 {
        self.data
            .get(key)
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_f64().map(|f| f as i64))
                    .or_else(|| v.as_bool().map(i64::from))
                    .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
            })
            .unwrap_or(default)
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.get_i64(key, 0) == 1
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.data.get(key).and_then(Value::as_str)
    }

    pub fn set_i64(&mut self, key: &str, value: i64) {
        self.data
            .insert(key.to_string(), Value::Number(value.into()));
        self.dirty = true;
    }

    pub fn set_str(&mut self, key: &str, value: &str) {
        self.data
            .insert(key.to_string(), Value::String(value.to_string()));
        self.dirty = true;
    }

    pub fn remove(&mut self, key: &str) {
        if self.data.remove(key).is_some() {
            self.dirty = true;
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn apply_fx506hf_defaults(&mut self, overwrite: bool) {
        if !overwrite && self.get_bool("fx506hf_tuned") {
            return;
        }

        let defaults = [
            ("charge_limit", 80),
            ("gpu_auto", 1),
            ("screen_auto", 1),
            ("show_usage", 1),
            // i5-11400H boost tuning: 4=Efficient Aggressive (Balanced), 2=Aggressive (Turbo), 0=Disabled (Silent)
            ("auto_boost_0", 4),
            ("auto_boost_1", 2),
            ("auto_boost_2", 0),
            // RTX 2050 70W thermal targets & Dynamic Boost (0-15W)
            ("gpu_temp_0", 83),
            ("gpu_temp_1", 87),
            ("gpu_temp_2", 78),
            ("gpu_boost_0", 15),
            ("gpu_boost_1", 15),
            ("gpu_boost_2", 0),
        ];

        for (key, val) in defaults {
            if overwrite || !self.data.contains_key(key) {
                self.set_i64(key, val);
            }
        }

        if overwrite {
            self.set_i64("charge_full", 0);
            for m in 0..=2 {
                self.remove(&format!("powermode_{m}"));
                self.remove(&format!("gpu_core_{m}"));
                self.remove(&format!("gpu_memory_{m}"));
                self.remove(&format!("gpu_clock_limit_{m}"));
                self.remove(&format!("gpu_power_{m}"));
                self.set_i64(&format!("auto_apply_{m}"), 0);
                self.set_i64(&format!("auto_apply_power_{m}"), 0);
            }
        }

        self.set_i64("fx506hf_tuned", 1);
    }

    pub fn flush(&mut self) -> io::Result<()> {
        let json = serde_json::to_string_pretty(&self.data).map_err(io::Error::other)?;
        write_atomic(&self.primary_path, &json)?;
        self.dirty = false;
        sync_fallback_config(&self.primary_path, &self.fallback_path, &json);
        Ok(())
    }
}

fn sync_fallback_config(primary: &Path, fallback: &Path, json: &str) {
    if primary == fallback || !win32::is_elevated() {
        return;
    }
    let Some(dir) = fallback.parent() else {
        return;
    };
    if win32::is_reparse_point(dir) {
        return;
    }
    let _ = fs::create_dir_all(dir);
    if win32::is_admin_owned_dir(dir) {
        let _ = write_atomic(fallback, json);
    }
}

fn can_safely_read(path: &Path, is_system: bool) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    if !path.is_file() || win32::is_reparse_point(path) || win32::is_reparse_point(dir) {
        return false;
    }
    if is_system && !win32::is_admin_owned_dir(dir) {
        return false;
    }
    true
}

pub fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    let Some(dir) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing parent directory",
        ));
    };

    if win32::is_reparse_point(dir) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to write inside reparse point",
        ));
    }
    fs::create_dir_all(dir)?;

    let tmp_path = PathBuf::from(format!("{}.tmp", path.display()));
    if win32::is_reparse_point(&tmp_path) || win32::is_reparse_point(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to follow reparse point target",
        ));
    }

    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, path)?;

    let bak_path = PathBuf::from(format!("{}.bak", path.display()));
    if bak_path.exists() && !win32::is_reparse_point(&bak_path) {
        let _ = fs::remove_file(&bak_path);
    }
    Ok(())
}

fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }

        if b == b',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                i += 1;
                continue;
            }
        }

        out.push(b);
        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn recover_scalar_pairs(raw: &str) -> Map<String, Value> {
    let mut map = Map::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }

        let Some((key, after_key)) = parse_json_string(raw, i) else {
            i += 1;
            continue;
        };

        let mut j = after_key;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            i = after_key;
            continue;
        }

        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }

        if bytes[j] == b'"' {
            if let Some((val_str, after_val)) = parse_json_string(raw, j) {
                map.insert(key, Value::String(val_str));
                i = after_val;
                continue;
            }
        } else if let Some((val, after_val)) = parse_primitive_literal(raw, j) {
            map.insert(key, val);
            i = after_val;
            continue;
        }

        i = j + 1;
    }

    map
}

fn parse_json_string(raw: &str, start: usize) -> Option<(String, usize)> {
    let bytes = raw.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut escape = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
        } else if b == b'\\' {
            escape = true;
        } else if b == b'"' {
            let slice = &raw[start..=i];
            if let Ok(decoded) = serde_json::from_str::<String>(slice) {
                return Some((decoded, i + 1));
            }
            return None;
        }
        i += 1;
    }
    None
}

fn parse_primitive_literal(raw: &str, start: usize) -> Option<(Value, usize)> {
    let bytes = raw.as_bytes();
    let mut end = start;
    while end < bytes.len()
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b',' | b'}' | b']')
    {
        end += 1;
    }
    if end == start {
        return None;
    }
    let token = &raw[start..end];
    serde_json::from_str::<Value>(token)
        .ok()
        .map(|val| (val, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tempfile_test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rust_helper_cfg_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn recovers_valid_keys_from_broken_json_and_strips_trailing_commas() {
        let broken =
            r#"{ "charge_limit": 80, "gpu_auto": 1, BROKEN_TOKEN "performance_mode": 2, }"#;
        let recovered = AppConfig::parse_lenient_or_recover(broken).unwrap();
        assert_eq!(
            recovered.get("charge_limit").and_then(Value::as_i64),
            Some(80)
        );
        assert_eq!(recovered.get("gpu_auto").and_then(Value::as_i64), Some(1));
        assert_eq!(
            recovered.get("performance_mode").and_then(Value::as_i64),
            Some(2)
        );
    }

    #[test]
    fn atomic_write_replaces_target_without_leaving_tmp_or_bak() {
        let dir = tempfile_test_dir();
        let cfg_path = dir.join("config.json");
        let bak_path = dir.join("config.json.bak");
        fs::write(&bak_path, "{}").unwrap();

        write_atomic(&cfg_path, r#"{"charge_limit":80}"#).unwrap();

        assert!(cfg_path.exists());
        assert!(!dir.join("config.json.tmp").exists());
        assert!(!bak_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn applies_fx506hf_defaults_once_unless_overwritten() {
        let dir = tempfile_test_dir();
        let mut cfg = AppConfig {
            primary_path: dir.join("config.json"),
            fallback_path: dir.join("fallback.json"),
            data: Map::new(),
            dirty: false,
        };
        cfg.apply_fx506hf_defaults(false);
        assert_eq!(cfg.get_i64("charge_limit", 0), 80);
        assert_eq!(cfg.get_i64("auto_boost_0", -1), 4);
        assert_eq!(cfg.get_i64("gpu_temp_1", 0), 87);

        cfg.set_i64("charge_limit", 60);
        cfg.apply_fx506hf_defaults(false);
        assert_eq!(cfg.get_i64("charge_limit", 0), 60);

        cfg.apply_fx506hf_defaults(true);
        assert_eq!(cfg.get_i64("charge_limit", 0), 80);
        let _ = fs::remove_dir_all(&dir);
    }
}
