//! Active virtual-terminal hook for `/sys/class/tty/tty0/active`.

use alloc::string::String;

#[cfg(not(test))]
use kernel_core::sync::SpinLock;

/// Callback returning the active VT name (`tty1`, `tty2`, ...).
pub type VtActiveHook = fn() -> String;

#[cfg(not(test))]
static VT_ACTIVE_HOOK: SpinLock<Option<VtActiveHook>> = SpinLock::new(None);

#[cfg(test)]
std::thread_local! {
    static VT_ACTIVE_HOOK: core::cell::Cell<Option<VtActiveHook>> =
        const { core::cell::Cell::new(None) };
}

/// Install the kernel hook reporting the active VT.
pub fn set_vt_active_hook(hook: VtActiveHook) {
    #[cfg(not(test))]
    {
        *VT_ACTIVE_HOOK.lock() = Some(hook);
    }
    #[cfg(test)]
    {
        VT_ACTIVE_HOOK.with(|slot| slot.set(Some(hook)));
    }
}

/// Remove the active VT hook.
pub fn clear_vt_active_hook() {
    #[cfg(not(test))]
    {
        *VT_ACTIVE_HOOK.lock() = None;
    }
    #[cfg(test)]
    {
        VT_ACTIVE_HOOK.with(|slot| slot.set(None));
    }
}

/// Active VT name reported by `/sys/class/tty/tty0/active`.
pub(super) fn active_tty() -> String {
    #[cfg(not(test))]
    let hook = *VT_ACTIVE_HOOK.lock();
    #[cfg(test)]
    let hook = VT_ACTIVE_HOOK.with(|slot| slot.get());
    match hook {
        Some(hook) => hook(),
        None => String::from("tty1"),
    }
}
