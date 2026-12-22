//! Dynamic network-interface inventory and the kernel registration hook.
//!
//! `kernel-fs` cannot depend on `kernel-net`, so the kernel route/uevent glue
//! registers [`NetDeviceInfo`] snapshots through [`set_net_devices_hook`].
//! The net class calls the hook on every lookup and readdir so
//! `/sys/class/net/<iface>` exposes the attributes udev's `net_id` builtin and
//! `iproute2` read with values coherent with the network stack. Without a hook
//! (host tests and early boot) the lab fallback publishes `eth0` and `lo`.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(not(test))]
use kernel_core::sync::SpinLock;

use super::catalog::{Device, DeviceKind};

/// Maximum network interfaces published under `/sys/class/net`.
pub const MAX_NET_DEVICES: usize = 8;

/// Complete sysfs snapshot of one network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetDeviceInfo {
    pub name: String,
    pub ifindex: u32,
    pub iflink: u32,
    pub arp_type: u32,
    pub addr_len: u8,
    pub addr_assign_type: u8,
    pub dev_id: u32,
    pub flags: u32,
    pub mtu: u32,
    pub address: String,
    pub operstate: String,
    pub carrier: u8,
    pub speed: Option<u32>,
}

impl NetDeviceInfo {
    /// Default ethernet-shaped snapshot used by callers and tests.
    pub fn new(name: &str, ifindex: u32, arp_type: u32, address: &str) -> Self {
        Self {
            name: String::from(name),
            ifindex,
            iflink: ifindex,
            arp_type,
            addr_len: 6,
            addr_assign_type: 0,
            dev_id: 0,
            flags: 0,
            mtu: if arp_type == 772 { 65536 } else { 1500 },
            address: String::from(address),
            operstate: String::from("unknown"),
            carrier: 0,
            speed: None,
        }
    }
}

/// Callback returning the live network-interface inventory.
pub type NetDevicesHook = fn() -> Vec<NetDeviceInfo>;

#[cfg(not(test))]
static NET_DEVICES_HOOK: SpinLock<Option<NetDevicesHook>> = SpinLock::new(None);

#[cfg(test)]
std::thread_local! {
    static NET_DEVICES_HOOK: core::cell::Cell<Option<NetDevicesHook>> =
        const { core::cell::Cell::new(None) };
}

/// Install the kernel hook that returns the live network inventory.
pub fn set_net_devices_hook(hook: NetDevicesHook) {
    #[cfg(not(test))]
    {
        *NET_DEVICES_HOOK.lock() = Some(hook);
    }
    #[cfg(test)]
    {
        NET_DEVICES_HOOK.with(|slot| slot.set(Some(hook)));
    }
}

/// Remove the network hook and fall back to the lab inventory.
pub fn clear_net_devices_hook() {
    #[cfg(not(test))]
    {
        *NET_DEVICES_HOOK.lock() = None;
    }
    #[cfg(test)]
    {
        NET_DEVICES_HOOK.with(|slot| slot.set(None));
    }
}

fn current_hook() -> Option<NetDevicesHook> {
    #[cfg(not(test))]
    {
        *NET_DEVICES_HOOK.lock()
    }
    #[cfg(test)]
    {
        NET_DEVICES_HOOK.with(|slot| slot.get())
    }
}

/// Devices published by the net class, sorted by interface name.
pub(super) fn devices() -> Vec<Device> {
    let mut infos = match current_hook() {
        Some(hook) => hook(),
        None => lab_devices(),
    };
    infos.truncate(MAX_NET_DEVICES);
    infos.sort_by(|left, right| left.name.cmp(&right.name));
    infos
        .into_iter()
        .map(|info| Device {
            name: info.name.clone(),
            kind: DeviceKind::Net {
                info: Arc::new(info),
            },
        })
        .collect()
}

fn lab_devices() -> Vec<NetDeviceInfo> {
    let mut eth0 = NetDeviceInfo::new("eth0", 2, 1, "00:00:00:00:00:00");
    eth0.flags = 0x43;
    eth0.mtu = 1500;
    eth0.operstate = String::from("up");
    eth0.carrier = 1;
    eth0.speed = Some(10000);
    let mut lo = NetDeviceInfo::new("lo", 1, 772, "00:00:00:00:00:00");
    lo.flags = 0x49;
    lo.mtu = 65536;
    lo.operstate = String::from("unknown");
    lo.carrier = 1;
    alloc::vec![eth0, lo]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_interface_defaults_are_consistent() {
        let eth = NetDeviceInfo::new("eth0", 2, 1, "02:00:00:00:00:01");
        assert_eq!(eth.iflink, 2);
        assert_eq!(eth.addr_len, 6);
        assert_eq!(eth.mtu, 1500);
        let lo = NetDeviceInfo::new("lo", 1, 772, "00:00:00:00:00:00");
        assert_eq!(lo.mtu, 65536);
        assert_eq!(MAX_NET_DEVICES, 8);
    }
}
