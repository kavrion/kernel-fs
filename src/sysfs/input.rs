//! Dynamic input-device inventory and the kernel registration hook.
//!
//! `kernel-fs` cannot depend on the `kernel` crate, so the input driver
//! registers [`InputDeviceInfo`] snapshots through [`set_input_devices_hook`].
//! The sysfs input class calls the hook on every lookup and readdir so
//! `/sys/class/input` and `/sys/devices/virtual/input` mirror the live evdev
//! nodes. Without a hook (host tests and early boot) the lab fallback
//! publishes `event0` (keyboard) and `event1` (pointer).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(not(test))]
use kernel_core::sync::SpinLock;

use super::catalog::{Device, DeviceKind};

/// Linux input major.
pub const INPUT_MAJOR: u32 = 13;
/// Minor of `event0`; device `slot` uses `INPUT_MINOR_BASE + slot`.
pub const INPUT_MINOR_BASE: u32 = 64;
/// Maximum evdev nodes published under `/sys/class/input`.
pub const MAX_INPUT_DEVICES: usize = 32;
/// Number of 64-bit words in the key-capability bitmap (`KEY_CNT = 0x300`).
pub const INPUT_KEY_WORDS: usize = 12;
/// Number of absolute axes tracked by the evdev ioctl surface (`ABS_MAX + 1`).
pub const INPUT_ABS_COUNT: usize = 64;

/// Range and resolution metadata of one absolute axis, mirroring the Linux
/// `struct input_absinfo` fields published for `EVIOCGABS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputAbsInfo {
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

/// Complete identity and capability snapshot of one evdev device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDeviceInfo {
    pub name: String,
    pub phys: String,
    pub uniq: String,
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub ev_bits: u64,
    pub key_bits: [u64; INPUT_KEY_WORDS],
    pub rel_bits: u64,
    pub abs_bits: u64,
    pub msc_bits: u64,
    pub sw_bits: u64,
    pub led_bits: u64,
    pub snd_bits: u64,
    pub ff_bits: u64,
    pub prop_bits: u64,
    pub abs_info: [InputAbsInfo; INPUT_ABS_COUNT],
}

impl Default for InputDeviceInfo {
    fn default() -> Self {
        Self {
            name: String::new(),
            phys: String::new(),
            uniq: String::new(),
            bustype: 0,
            vendor: 0,
            product: 0,
            version: 0,
            ev_bits: 0,
            key_bits: [0; INPUT_KEY_WORDS],
            rel_bits: 0,
            abs_bits: 0,
            msc_bits: 0,
            sw_bits: 0,
            led_bits: 0,
            snd_bits: 0,
            ff_bits: 0,
            prop_bits: 0,
            abs_info: [InputAbsInfo::default(); INPUT_ABS_COUNT],
        }
    }
}

impl InputDeviceInfo {
    /// Snapshot with the given product name and zeroed capabilities.
    pub fn new(name: &str) -> Self {
        Self {
            name: String::from(name),
            ..Self::default()
        }
    }
}

/// Callback returning the live evdev inventory in `/dev/input/eventN` order.
pub type InputDevicesHook = fn() -> Vec<InputDeviceInfo>;

#[cfg(not(test))]
static INPUT_DEVICES_HOOK: SpinLock<Option<InputDevicesHook>> = SpinLock::new(None);

#[cfg(test)]
std::thread_local! {
    static INPUT_DEVICES_HOOK: core::cell::Cell<Option<InputDevicesHook>> =
        const { core::cell::Cell::new(None) };
}

/// Install the kernel hook that returns the live input inventory.
pub fn set_input_devices_hook(hook: InputDevicesHook) {
    #[cfg(not(test))]
    {
        *INPUT_DEVICES_HOOK.lock() = Some(hook);
    }
    #[cfg(test)]
    {
        INPUT_DEVICES_HOOK.with(|slot| slot.set(Some(hook)));
    }
}

/// Remove the input hook and fall back to the lab inventory.
pub fn clear_input_devices_hook() {
    #[cfg(not(test))]
    {
        *INPUT_DEVICES_HOOK.lock() = None;
    }
    #[cfg(test)]
    {
        INPUT_DEVICES_HOOK.with(|slot| slot.set(None));
    }
}

fn current_hook() -> Option<InputDevicesHook> {
    #[cfg(not(test))]
    {
        *INPUT_DEVICES_HOOK.lock()
    }
    #[cfg(test)]
    {
        INPUT_DEVICES_HOOK.with(|slot| slot.get())
    }
}

/// Devices published by the input class, sorted as `event0`, `event1`, ... .
pub(super) fn devices() -> Vec<Device> {
    let infos = match current_hook() {
        Some(hook) => hook(),
        None => lab_devices(),
    };
    infos
        .into_iter()
        .take(MAX_INPUT_DEVICES)
        .enumerate()
        .map(|(slot, info)| {
            let minor = INPUT_MINOR_BASE.saturating_add(slot as u32);
            Device {
                name: format!("event{slot}"),
                kind: DeviceKind::Input {
                    major: INPUT_MAJOR,
                    minor,
                    devname: format!("input/event{slot}"),
                    info: Arc::new(info),
                },
            }
        })
        .collect()
}

fn lab_devices() -> Vec<InputDeviceInfo> {
    const KEYBOARD_KEY_BITS: [u64; INPUT_KEY_WORDS] = [
        0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    const POINTER_KEY_BITS: [u64; INPUT_KEY_WORDS] = [0, 0, 0, 0, 0x001f_0000, 0, 0, 0, 0, 0, 0, 0];
    let zero_abs = [InputAbsInfo::default(); INPUT_ABS_COUNT];
    alloc::vec![
        InputDeviceInfo {
            name: String::from("Kavrion input"),
            phys: String::from("virtio-input/0"),
            uniq: String::new(),
            bustype: 0x0006,
            vendor: 0x0627,
            product: 0x0001,
            version: 0x0001,
            ev_bits: 0x0002_0013,
            key_bits: KEYBOARD_KEY_BITS,
            rel_bits: 0,
            abs_bits: 0,
            msc_bits: 0,
            sw_bits: 0,
            led_bits: 0,
            snd_bits: 0,
            ff_bits: 0,
            prop_bits: 0,
            abs_info: zero_abs,
        },
        InputDeviceInfo {
            name: String::from("Kavrion pointer"),
            phys: String::from("virtio-input/1"),
            uniq: String::new(),
            bustype: 0x0006,
            vendor: 0x0627,
            product: 0x0002,
            version: 0x0001,
            ev_bits: 0x0000_0007,
            key_bits: POINTER_KEY_BITS,
            rel_bits: 0x0000_0103,
            abs_bits: 0,
            msc_bits: 0,
            sw_bits: 0,
            led_bits: 0,
            snd_bits: 0,
            ff_bits: 0,
            prop_bits: 0x0000_0001,
            abs_info: zero_abs,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_device_defaults_to_an_empty_capability_set() {
        let info = InputDeviceInfo::new("Test device");
        assert_eq!(info.name, "Test device");
        assert!(info.phys.is_empty());
        assert_eq!(info.ev_bits, 0);
        assert_eq!(info.key_bits, [0; INPUT_KEY_WORDS]);
        assert_eq!(info.abs_info.len(), INPUT_ABS_COUNT);
    }
}
