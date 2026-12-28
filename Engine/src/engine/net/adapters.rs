use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use std::net::Ipv4Addr;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Adapter {
    pub id: String,
    pub name: String,
    pub address: String,
    #[serde(skip)]
    pub index: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RawAdapter {
    pub id: String,
    pub name: String,
    pub index: u32,
    pub up: bool,
    pub hardware: bool,
    pub loopback: bool,
    pub ipv4: Vec<Ipv4Addr>,
    pub ipv6: Vec<std::net::Ipv6Addr>,
    pub ipv4_gateways: Vec<Ipv4Addr>,
}

pub fn allowed(ip: Ipv4Addr) -> bool {
    let b = ip.octets();
    b[0] != 0
        && b[0] != 127
        && b[0] < 224
        && !(b[0] == 169 && b[1] == 254)
        && !(b[0] == 198 && (b[1] == 18 || b[1] == 19))
}

pub fn select_physical(raw: &[RawAdapter]) -> Vec<Adapter> {
    raw.iter()
        .filter(|a| a.up && a.hardware && !a.loopback)
        .filter(|a| a.ipv4_gateways.iter().any(|g| !g.is_unspecified()))
        .filter_map(|a| {
            let address = a.ipv4.iter().copied().find(|ip| allowed(*ip))?;
            Some(Adapter {
                id: a.id.clone(),
                name: a.name.clone(),
                address: address.to_string(),
                index: a.index,
            })
        })
        .collect()
}

static TUN_INTERFACE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:meta|tun|wintun|clash|mihomo|sing-?box|v2rocket|v2ray|xray|tap|teredo|wsl|hyper-?v|vethernet|vmware|vmnet|virtualbox|vbox|tailscale|zerotier|hamachi|bluetooth|loopback|ppp|wan miniport)").unwrap()
});

fn is_private_lan(ip: Ipv4Addr) -> bool {
    let b = ip.octets();
    b[0] == 10 || (b[0] == 192 && b[1] == 168) || (b[0] == 172 && (16..=31).contains(&b[1]))
}

pub fn pick_direct_ipv4(raw: &[RawAdapter], forced: Option<&str>) -> Option<String> {
    if let Some(forced) = forced.map(str::trim).filter(|v| !v.is_empty()) {
        return Some(forced.to_string());
    }
    let candidates: Vec<Ipv4Addr> = raw
        .iter()
        .filter(|a| a.up && !a.loopback && !TUN_INTERFACE.is_match(&a.name))
        .flat_map(|a| a.ipv4.iter().copied())
        .filter(|ip| allowed(*ip))
        .collect();

    candidates
        .iter()
        .find(|ip| is_private_lan(**ip))
        .or(candidates.first())
        .map(|ip| ip.to_string())
}

pub fn physical_adapters() -> Result<Vec<Adapter>, String> {
    Ok(select_physical(&list()?))
}

pub fn find_direct_ipv4_address(forced: Option<&str>) -> Option<String> {
    let raw = list().unwrap_or_default();
    pick_direct_ipv4(&raw, forced)
}

pub fn fingerprint() -> String {
    match list() {
        Ok(raw) => raw
            .iter()
            .filter(|a| a.up)
            .map(|a| format!("{}|{}|{:?}|{:?}", a.id, a.name, a.ipv4, a.ipv6))
            .collect::<Vec<_>>()
            .join(";"),
        Err(error) => format!("error:{error}"),
    }
}

pub fn list() -> Result<Vec<RawAdapter>, String> {
    Err("Direct tunnel bypass requires Windows".into())
}
