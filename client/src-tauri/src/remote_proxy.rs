//! Per-user routing for outbound desktop control sessions.
use serde::Serialize;
use std::sync::LazyLock;
use tokio::sync::watch;

pub static CHANGES: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::channel(()).0);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    choice: String,
    endpoint: Option<String>,
    error: Option<String>,
}

#[cfg(windows)]
mod settings {
    use anyhow::{Context, Result, bail, ensure};
    use std::io::ErrorKind;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    const APP: &str = r"Software\Airhand";
    const SYSTEM: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    fn value<T: winreg::types::FromRegValue>(key: &RegKey, name: &str) -> Result<Option<T>> {
        match key.get_value(name) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn choice() -> Result<String> {
        let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(APP) {
            Ok(k) => k,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok("direct".into()),
            Err(e) => return Err(e.into()),
        };
        Ok(value(&key, "ControllerProxy")?.unwrap_or_else(|| "direct".into()))
    }
    fn address(s: &str) -> Result<&str> {
        let addr = s.strip_prefix("socks5://").unwrap_or(s);
        let (host, port) = addr.rsplit_once(':').context("Expected SOCKS5 host:port")?;
        ensure!(
            port.parse::<u16>().is_ok_and(|p| p != 0) && port.bytes().all(|b| b.is_ascii_digit()),
            "Invalid SOCKS5 port"
        );
        if host.starts_with('[') {
            ensure!(
                host.strip_prefix('[')
                    .and_then(|v| v.strip_suffix(']'))
                    .and_then(|v| v.parse::<std::net::Ipv6Addr>().ok())
                    .is_some(),
                "Invalid IPv6 address"
            );
        } else {
            ensure!(
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
                "Expected SOCKS5 host:port without credentials or path"
            );
        }
        Ok(addr)
    }

    fn bypass(pattern: &str, host: &str) -> bool {
        if pattern.eq_ignore_ascii_case("<local>") {
            return !host.contains(['.', ':']);
        }
        let pattern = pattern.to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        let mut parts = pattern.split('*');
        let Some(rest) = host.strip_prefix(parts.next().unwrap()) else {
            return false;
        };
        let mut rest = rest;
        let mut parts = parts.peekable();
        if parts.peek().is_none() {
            return rest.is_empty();
        }
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return rest.ends_with(part);
            }
            let Some((_, after)) = rest.split_once(part) else {
                return false;
            };
            rest = after;
        }
        false
    }

    pub fn route(choice: &str, server: &str) -> Result<Option<String>> {
        if choice == "direct" {
            return Ok(None);
        }
        if choice != "system" {
            return Ok(Some(address(choice)?.to_owned()));
        }
        let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey(SYSTEM)?;
        if value::<String>(&key, "AutoConfigURL")?.is_some_and(|s| !s.is_empty()) {
            bail!("PAC is unsupported for UDP. Select a SOCKS5 or mixed port manually.");
        }
        if value::<u32>(&key, "ProxyEnable")?.unwrap_or(0) == 0 {
            return Ok(None);
        }
        let host = server
            .rsplit_once(':')
            .map_or(server, |(h, _)| h)
            .trim_matches(['[', ']']);
        if value::<String>(&key, "ProxyOverride")?
            .unwrap_or_default()
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .any(|p| bypass(p, host))
        {
            return Ok(None);
        }
        let list: String =
            value(&key, "ProxyServer")?.context("Windows proxy is enabled without an address")?;
        let mut selected = None;
        for item in list.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((kind, addr)) = item.split_once('=') {
                if kind.eq_ignore_ascii_case("socks") {
                    selected = Some(addr);
                    break;
                }
                if kind.eq_ignore_ascii_case("http") || kind.eq_ignore_ascii_case("https") {
                    selected.get_or_insert(addr);
                }
            } else {
                selected.get_or_insert(item);
            }
        }
        let addr = selected.context("Windows has no suitable proxy address")?;
        Ok(Some(
            address(addr.strip_prefix("http://").unwrap_or(addr))?.to_owned(),
        ))
    }
    pub fn save(choice: &str) -> Result<()> {
        if choice != "direct" && choice != "system" {
            address(choice)?;
        }
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(APP)?;
        key.set_value("ControllerProxy", &choice)?;
        Ok(())
    }
}
#[cfg(windows)]
pub fn resolve(server: &str) -> anyhow::Result<Option<String>> {
    settings::route(&settings::choice()?, server)
}
#[tauri::command]
pub fn get_remote_proxy() -> Result<Status, String> {
    #[cfg(windows)]
    {
        let choice = settings::choice().map_err(|e| e.to_string())?;
        let result = settings::route(&choice, &crate::config::link().server);
        let (endpoint, error) = match result {
            Ok(v) => (v, None),
            Err(e) => (None, Some(e.to_string())),
        };
        Ok(Status {
            choice,
            endpoint,
            error,
        })
    }
    #[cfg(not(windows))]
    Err("Proxy settings are available on Windows".into())
}
#[tauri::command]
pub fn set_remote_proxy(choice: String) -> Result<Status, String> {
    #[cfg(windows)]
    {
        settings::save(choice.trim()).map_err(|e| e.to_string())?;
        CHANGES.send_replace(());
        get_remote_proxy()
    }
    #[cfg(not(windows))]
    {
        let _ = choice;
        Err("Proxy settings are available on Windows".into())
    }
}
