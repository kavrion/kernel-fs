//! Dynamic DRM connector inventory (`/sys/class/drm/card0-<Type>-<id>`).
//!
//! `kernel-fs` cannot depend on the DRM driver, so the kernel registers a
//! hook that returns one [`DrmConnectorInfo`] per connector on every sysfs
//! lookup/readdir/read. Without a hook (host tests and early boot) the class
//! only publishes `card0` and `renderD128`.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(not(test))]
use kernel_core::sync::SpinLock;

use super::catalog::{Device, DeviceKind};

/// Connector attributes served under `/sys/class/drm/<name>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmConnectorInfo {
    /// Connector directory name, for example `card0-Virtual-1`.
    pub name: String,
    /// `connected`, `disconnected` or `unknown`.
    pub status: String,
    /// Mode names in `GETCONNECTOR` order.
    pub modes: Vec<String>,
    /// Raw 128-byte EDID block (empty when unavailable).
    pub edid: Vec<u8>,
    /// Whether the connector is currently attached to an active CRTC.
    pub enabled: bool,
    /// DPMS state name (`On`, `Standby`, `Suspend`, `Off`).
    pub dpms: String,
}

/// Callback returning the live DRM connector inventory.
pub type DrmConnectorsHook = fn() -> Vec<DrmConnectorInfo>;

#[cfg(not(test))]
static DRM_CONNECTORS_HOOK: SpinLock<Option<DrmConnectorsHook>> = SpinLock::new(None);

#[cfg(test)]
std::thread_local! {
    static DRM_CONNECTORS_HOOK: core::cell::Cell<Option<DrmConnectorsHook>> =
        const { core::cell::Cell::new(None) };
}

/// Install the kernel hook that returns the live connector inventory.
pub fn set_drm_connectors_hook(hook: DrmConnectorsHook) {
    #[cfg(not(test))]
    {
        *DRM_CONNECTORS_HOOK.lock() = Some(hook);
    }
    #[cfg(test)]
    {
        DRM_CONNECTORS_HOOK.with(|slot| slot.set(Some(hook)));
    }
}

/// Remove the connector hook (host tests / teardown).
pub fn clear_drm_connectors_hook() {
    #[cfg(not(test))]
    {
        *DRM_CONNECTORS_HOOK.lock() = None;
    }
    #[cfg(test)]
    {
        DRM_CONNECTORS_HOOK.with(|slot| slot.set(None));
    }
}

fn current_hook() -> Option<DrmConnectorsHook> {
    #[cfg(not(test))]
    {
        *DRM_CONNECTORS_HOOK.lock()
    }
    #[cfg(test)]
    {
        DRM_CONNECTORS_HOOK.with(|slot| slot.get())
    }
}

/// Connector devices appended to the `drm` class inventory.
pub(super) fn devices() -> Vec<Device> {
    let Some(hook) = current_hook() else {
        return Vec::new();
    };
    hook()
        .into_iter()
        .map(|info| Device {
            name: info.name.clone(),
            kind: DeviceKind::DrmConnector {
                info: Arc::new(info),
            },
        })
        .collect()
}
