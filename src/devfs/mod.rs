//! devtmpfs with fixed character nodes, dynamic registrations and symlinks.
//!
//! Every [`DevFs::mount`] builds a fresh tree with the usual character nodes
//! plus the PTY entry points:
//!
//! | Node | Read | Write |
//! |---|---|---|
//! | `null` | EOF (`0`) | discards, returns `len` |
//! | `zero` | fills with zeros | discards, returns `len` |
//! | `full` | fills with zeros | `ENOSPC` |
//! | `random`, `urandom` | xorshift64* bytes | discards, returns `len` |
//! | `console`, `tty`, `ttyS0`, `tty0`, `tty1` | console callback | console callback |
//! | `ptmx` | `ENXIO` (opened through the descriptor layer) | `ENXIO` |
//! | `pts/` | directory; slaves are resolved by the descriptor layer | - |
//!
//! The `ttyS0`, `tty0` and `tty1` aliases exist so systemd/getty can open the serial
//! console by its usual name: both use the same callbacks, mode `0o600` and
//! termios state as `console`/`tty`.
//!
//! Los dispositivos de bloque viven en un registro global
//! ([`register_block_device`]) independiente del montaje: registrarlos antes o
//! después de montar `/dev` publica el mismo nodo `S_IFBLK`, y
//! [`unregister_block_device`] lo retira. Los nombres no pueden colisionar con
//! los nodos de caracteres fijos. Las lecturas de bloque deben estar alineadas
//! a 512 bytes y se reenvían a [`crate::block::BlockDevice`]; las escrituras y
//! el truncado fallan con `EROFS` (o `EOPNOTSUPP` si el registro es escribible).
//! Todavía no existe un modelo de eventos hotplug.
//!
//! Los dispositivos de caracteres dinámicos viven en
//! [`crate::char`] y se publican con [`register_char_device`]. Aceptan nombres
//! anidados (`dri/card0`): los directorios intermedios aparecen en el árbol
//! montado y desaparecen al retirar el último nodo, de modo que
//! `/dev/dri/card0` sólo existe mientras el driver DRM lo registra. Los nodos
//! dinámicos usan permisos `0o600` (sólo root) y exponen su
//! [`crate::char::CharDevice`] mediante [`crate::vfs::Inode::char_device`],
//! que la capa de descriptores usa para `read`, `write`, `ioctl`, `poll` y
//! `mmap`.
//!
//! Los symlinks dinámicos (por ejemplo `/dev/log` ->
//! `/run/systemd/journal/dev-log`) se crean con [`crate::vfs::Inode::symlink`]
//! y se guardan en un registro global con inodos propios, modo `S_IFLNK | 0o777`
//! y `size()` igual a la longitud del target. El path walk del VFS los sigue
//! mediante `size()` + `read()` (el `readlink` genérico) y respeta
//! `O_NOFOLLOW`/`resolve_nofollow`; [`crate::vfs::Inode::unlink`] solo elimina
//! symlinks dinámicos y deja intactos los nodos fijos, los dispositivos y los
//! directorios. Los nombres se validan contra los nodos fijos, los registros
//! de bloque y de caracteres y el propio registro de symlinks.
//!
//! The two random nodes are **not** a CSPRNG; they only provide non-repeating
//! boot-time data. Console and tty delegate to function pointers installed by
//! the kernel through [`set_console_io`]; without them both operations fail
//! with `ENXIO`. Reads may block until the first byte because the kernel
//! callback wraps the polling UART read. `ptmx` and the dynamic `pts/N` opens
//! are intercepted by the kernel before the VFS, so this driver only exposes
//! their metadata.

use core::sync::atomic::{AtomicU32, Ordering};

use kernel_abi::types::Mode;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef, S_IFMT};

mod block;
mod links;
mod nodes;

pub use block::{
    block_device, block_device_names, block_device_numbers, block_device_size,
    register_block_device, reset_block_devices, unregister_block_device,
};
pub use links::reset_symlinks;
pub use nodes::{
    char_device, char_device_names, char_device_numbers, fixed_device_numbers,
    register_char_device, reset_char_devices, unregister_char_device,
};

#[cfg(test)]
mod tests;

/// Inode number of the devtmpfs root.
const ROOT_INO: u64 = 1;
/// First inode number handed out to a device node.
const FIRST_NODE_INO: u64 = 2;
/// Permissions of the regular character devices.
const DEVICE_PERMISSIONS: u32 = 0o666;
/// Permissions of `console` and the terminal aliases.
const CONSOLE_PERMISSIONS: u32 = 0o600;
/// Linux major/minor numbers of the fixed character nodes.
const CONSOLE_MAJOR: u32 = 5;
const CONSOLE_MINOR: u32 = 1;
const TTY_MAJOR: u32 = 5;
const TTY_MINOR: u32 = 0;
const PTMX_MAJOR: u32 = 5;
const PTMX_MINOR: u32 = 2;
const SERIAL_MAJOR: u32 = 4;
const SERIAL_MINOR: u32 = 64;
const VT_MAJOR: u32 = 4;
const VT_MINOR: u32 = 1;
const MEM_MAJOR: u32 = 1;
const NULL_MINOR: u32 = 3;
const ZERO_MINOR: u32 = 5;
const FULL_MINOR: u32 = 7;
const RANDOM_MINOR: u32 = 8;
const URANDOM_MINOR: u32 = 9;
/// Synthetic major number reported for registered block devices.
const BLOCK_MAJOR: u32 = 253;
/// Permissions of dynamically registered block devices.
const BLOCK_PERMISSIONS: u32 = 0o660;
/// Permissions of dynamically registered character devices (root only).
const CHAR_PERMISSIONS: u32 = 0o600;
/// First inode number handed out to a block device.
///
/// Static nodes use `2..=10`, so starting at 256 leaves room for future fixed
/// entries while keeping the values stable for a registration.
const FIRST_BLOCK_INO: u64 = 256;
/// Maximum accepted block-device name length (`NAME_MAX`).
const MAX_BLOCK_NAME_LEN: usize = 255;
/// Seed used when `rdtsc` and the inode number both yield zero (host tests).
const FALLBACK_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
/// Multiplier of the xorshift64* output function.
const XORSHIFT_MULTIPLIER: u64 = 0x2545_f491_4f6c_dd1d;

/// Console write callback: sends bytes to the kernel console.
pub type ConsoleWrite = fn(&[u8]);
/// Console read callback: blocks until at least one byte and returns the count.
pub type ConsoleRead = fn(&mut [u8]) -> usize;

#[derive(Clone, Copy)]
pub(super) struct ConsoleIo {
    pub(super) write: ConsoleWrite,
    pub(super) read: ConsoleRead,
}

pub(super) static CONSOLE_IO: SpinLock<Option<ConsoleIo>> = SpinLock::new(None);

/// Mutable metadata shared by devtmpfs nodes.
///
/// `set_mode` preserves the file-type bits of the node (`S_IFCHR`, `S_IFBLK`,
/// `S_IFDIR` or `S_IFLNK`) and replaces the permission bits; `set_owner` stores
/// the owner IDs. Atomics keep metadata reads lock-free so `stat` never takes a
/// global devtmpfs lock.
pub(super) struct DeviceMeta {
    mode: AtomicU32,
    uid: AtomicU32,
    gid: AtomicU32,
}

impl DeviceMeta {
    pub(super) fn new(mode: Mode) -> Self {
        Self {
            mode: AtomicU32::new(mode.get()),
            uid: AtomicU32::new(0),
            gid: AtomicU32::new(0),
        }
    }

    pub(super) fn mode(&self) -> Mode {
        Mode::new(self.mode.load(Ordering::Relaxed))
    }

    pub(super) fn uid(&self) -> u32 {
        self.uid.load(Ordering::Relaxed)
    }

    pub(super) fn gid(&self) -> u32 {
        self.gid.load(Ordering::Relaxed)
    }

    pub(super) fn set_mode(&self, mode: Mode) {
        let current = self.mode.load(Ordering::Relaxed);
        let updated = (current & S_IFMT) | (mode.get() & 0o7777);
        self.mode.store(updated, Ordering::Relaxed);
    }

    pub(super) fn set_owner(&self, uid: u32, gid: u32) {
        self.uid.store(uid, Ordering::Relaxed);
        self.gid.store(gid, Ordering::Relaxed);
    }
}

/// Install the console callbacks used by `console` and `tty`.
///
/// The kernel calls this once during VFS setup. A second call returns
/// [`KernelError::AlreadyExists`]; the caller may log the failure and keep
/// booting, since the nodes then answer `ENXIO`.
pub fn set_console_io(write: ConsoleWrite, read: ConsoleRead) -> KernelResult<()> {
    let mut slot = CONSOLE_IO.lock();
    if slot.is_some() {
        return Err(KernelError::AlreadyExists);
    }
    *slot = Some(ConsoleIo { write, read });
    Ok(())
}

/// Static devtmpfs driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevFs;

impl DevFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for DevFs {
    fn name(&self) -> &'static str {
        "devtmpfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(nodes::build_tree())
    }
}
