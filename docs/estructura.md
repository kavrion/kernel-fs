# kernel-fs — estructura

Referencia de organización del crate `kernel-fs`: qué hay en `src/`, qué
responsabilidad tiene cada archivo, dónde va el código nuevo y qué no debe
entrar en el repo.

## 1. Vista general

```text
kernel-fs/
├── Cargo.toml            # crate no_std; deps: kernel-abi, kernel-core, ext4-ro
├── README.md
├── LICENSE / NOTICE
├── rust-toolchain.toml
├── docs/
│   ├── README.md
│   ├── tecnica.md
│   └── estructura.md
└── src/
    ├── lib.rs
    ├── vfs.rs
    ├── path.rs
    ├── mount.rs
    ├── block.rs
    ├── partition.rs
    ├── tmpfs.rs
    ├── cpio_fs.rs
    ├── procfs.rs
    ├── procfs/tests.rs
    ├── devfs.rs
    ├── ext4.rs
    ├── ext4_fs.rs
    ├── btrfs.rs
    ├── overlay.rs
    ├── overlay/
    │   └── tests.rs
    └── sysfs.rs
```

No hay carpeta `tests/` de integración: los tests de host viven dentro de cada
módulo o en `<modulo>/tests.rs` cuando el archivo principal se acerca al límite
de tamaño (`overlay` es el primer caso).

## 2. Responsabilidad por archivo

| Archivo | Líneas | Responsabilidad | API principal |
|---|---:|---|---|
| `lib.rs` | 49 | Declara los módulos y re-exporta la API pública. No contiene lógica. | Re-exports de `Vfs`, `MountFlags`, `Tmpfs`, `ProcFs`, `DevFs`, `Ext4`, `Btrfs`, `OverlayFs`/`OverlayConfig`, `SysFs` y los traits del VFS. |
| `vfs.rs` | 639 | Objetos del VFS, contrato de inodo/fichero/filesystem y registro de montajes; identidad de caché y hook de modificación. | `Inode`, `File`, `FileSystem`, `Mount`, `InodeFile`, `Vfs`, `CacheId`, `next_fs_id`, `set_modify_hook`, `DirEntry`, `StatFs`, `FileType`, bits `S_IF*`. |
| `path.rs` | 211 | Normalización léxica de paths, join contra `cwd`, split padre/hijo y validación de nombres. | `normalize`, `resolve_at`, `split_parent`, `validate_name`, `MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`. |
| `mount.rs` | 176 | Flags de montaje y punto de montaje que envuelve un inodo raíz. | `MountFlags`, `MountPoint`; `MountPoint::covers` marca si un path cae bajo el punto y `Vfs::find_mount` elige el prefijo más largo. |
| `block.rs` | 200+ | Contrato de dispositivo de bloques síncrono y read-only; vistas de partición. | `BlockDevice`, `BLOCK_SIZE`, `PartitionDevice`, `SECTOR_SIZE`. |
| `partition.rs` | 500+ | Parser MBR/GPT con CRC32, protective MBR y límites. | `read_partitions`, `read_partitions_with_capacity`, `Partition`, `PartitionKind`. |
| `tmpfs.rs` | 581 | Filesystem en RAM con directorios y ficheros; locks por nodo, `fs_id`, hook de modificación y orden determinista en `readdir`. | `Tmpfs`, `Tmpfs::root`, `inode_count`, `fs_id`, `TMPFS_BLOCK_SIZE`, `TMPFS_MAX_FILE_SIZE`. |
| `cpio_fs.rs` | 563 | Initramfs read-only indexado por prefijo: índice de `CpioEntrySpec`, inos deterministas y `cache_id`. | `CpioFs::new(prefix, entries)`, `CpioFs::root`, `CpioEntrySpec`; `FileSystem`/`Inode` implementados. |
| `procfs.rs` | 700+ | procfs read-only con backend dinámico y fallback estático. | `ProcFs`, `ProcBackend`, `ProcProcess`, `set_backend`, `clear_backend`; uptime/meminfo/mounts/pid/self/fd/maps. |
| `devfs.rs` | 477 | devtmpfs estático con nodos de carácter reales y callbacks de consola. | `DevFs`, `set_console_io`, `ConsoleWrite`, `ConsoleRead`; nodos `null`, `zero`, `full`, `random`, `urandom`, `console`, `tty`. |
| `ext4.rs` | 509 | Estructuras on-disk de ext4, validación de geometría y sonda de montaje. | `Ext4Superblock`, `Ext4Inode`, `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`, `probe`, `mount_ro`, `Ext4`. |
| `ext4_fs.rs` | 347 | Adaptador VFS sobre `libs/ext4-ro`: monta el parser, expone inodos read-only y mapea errores. | `Ext4Device`, `Ext4Fs`, `Ext4Fs::new`, `root`; `FileSystem` e `Inode` implementados. |
| `btrfs.rs` | 336 | Superbloque btrfs, validación de geometría y sonda de montaje. | `BtrfsSuperblock`, `probe`, `mount_ro`, `Btrfs`. |
| `overlay.rs` | 659 | Overlay read/write sobre lower RO + upper RW: `OverlayInode`, `OverlayDir`, whiteouts y copy-up. | `OverlayConfig`, `OverlayFs::new(lower, upper, work)`, `WHITEOUT_PREFIX`, `LOWER_INO_FLAG`; `FileSystem`/`Inode` implementados. |
| `overlay/tests.rs` | 346 | Tests de host del overlay con tres `Tmpfs`. | Merge, whiteouts, copy-up, directorios, errores y `RDONLY`. |
| `sysfs.rs` | 46 | Placeholder de sysfs. | `SysFs`; `mount` devuelve `NotSupported`. |

## 3. Mapa de módulos

```text
lib
├── vfs ─────────> path
│   └────────────> mount (MountPoint, MountFlags)
├── mount ───────> vfs (InodeRef, Mount)
│   └────────────> path
├── tmpfs ───────> vfs, mount, path, kernel-core (sync)
├── cpio_fs ─────> vfs, mount, path
├── procfs ──────> tmpfs, vfs, mount
├── devfs ───────> vfs, mount, kernel-core (cpu, sync)
├── block ───────> kernel-core (KernelResult)
├── ext4 ────────> vfs, mount
├── ext4_fs ─────> vfs, mount, block, ext4-ro
├── btrfs ───────> vfs, mount
├── overlay ─────> vfs, mount, path, kernel-core (sync)
└── sysfs ───────> vfs, mount
```

`vfs` y `mount` se referencian entre sí dentro del mismo crate porque los
tipos se complementan (`Vfs` usa `MountPoint`; `MountPoint` implementa
`Mount`). No es una dependencia circular entre crates. Los drivers de
filesystem dependen de `vfs`/`mount`; el VFS no conoce ningún driver concreto.
Todos los módulos usan además `kernel-core` para `KernelError`/`KernelResult`;
el mapa solo detalla las dependencias estructurales.

## 4. Dónde añadir código

### Nuevo filesystem

1. Crea `src/<fs>.rs` e implementa `FileSystem` (`name` y `mount`) y, si el
   montaje devuelve nodos, el trait `Inode` para el tipo de inodo raíz.
2. Declara `pub mod <fs>;` y añade el re-export en `src/lib.rs` si es API
   pública.
3. Añade tests de host en el mismo archivo. Usa `Tmpfs` como padre o como
   fuente de nodos si el FS es sintético, como hace `procfs`.
4. Si es un filesystem on-disk con un parser complejo, extrae el parser puro a
   `libs/<nombre>-ro/` según el estándar 19 §2.3 y deja en este crate solo el
   adaptador VFS y la sonda. `ext4-ro` es el ejemplo: `ext4_fs.rs` conecta el
   trait `block::BlockDevice` con el parser y construye `Ext4Inode`.

### Cambios en overlay

1. Añade la operación a `OverlayInode`/`OverlayDir` en `overlay.rs` y mantén
   las reglas de visibilidad: whiteout `.wh.<name>` primero, upper después y
   fallback a lower.
2. Si la operación muta un fichero lower, haz copy-up de datos antes de
   escribir; si afecta a un directorio, crea la cadena de padres upper con el
   modo mínimo y no copies metadatos que el driver no modela.
3. Los tests van en `overlay/tests.rs` con tres `Tmpfs` (lower, upper, work),
   cubriendo `RDONLY`, `ENOENT`, `EISDIR`/`ENOTDIR` y el estado del árbol upper
   (whiteouts incluidos).
4. Si el archivo supera el límite blando, divide a `src/overlay/` con `mod.rs`,
   `inode.rs`, `dir.rs` y `tests.rs`, como indica el estándar 19 §2.1.

### Nueva operación del VFS

1. Añade el método al trait correspondiente en `vfs.rs` (`Inode`, `File`,
   `FileSystem` o `Mount`) con implementación por defecto
   `Err(KernelError::NotSupported)` si es opcional.
2. Implementa el método en los drivers que lo soporten (`tmpfs`, `procfs`,
   `devfs` o un FS nuevo).
3. Añade el caso de error esperado (`ENOTDIR`, `EISDIR`, `EROFS`, etc.) y un
   test en el módulo que corresponda.

### Nuevo nodo especial

- **devtmpfs**: añade la entrada a la tabla `NODES` de `devfs.rs`; si el
  comportamiento es nuevo, amplía `DevKind` y los `match` de `read`/`write`.
- **procfs**: añade la constante de contenido y la entrada a `ROOT_FILES` o
  `PROCESS_FILES` en `procfs.rs`. Si el contenido deja de ser estático, crea un
  `Inode` propio en vez de escribir en el `Tmpfs` privado.
- **flags o tipos nuevos**: van a `kernel-abi`, no a este crate.

### Nuevo flag de montaje

Añade la constante a `MountFlags` en `mount.rs`. Son flags internos del kernel,
no los `MS_*` del ABI de userspace; la traducción desde `mount(2)` se hace en
`kernel`.

### Nuevos tests

- Unitarios: `#[cfg(test)] mod tests` al final del archivo afectado, con
  `use super::*;`. Sigue el patrón existente: `Tmpfs` para VFS/paths y árboles
  sintéticos, y fabricación de imágenes en memoria para ext4/btrfs.
- Integración/e2e: en `kernel-tests` (arranque, montajes reales, syscalls).
- No crees un directorio `tests/` en este repo; no es el patrón del workspace.

## 5. Tests actuales

| Módulo | Tests | Cubre |
|---|---:|---|
| `path` | 5 | Normalización, join, límites, split y nombres. |
| `vfs` | 5 | Resolución, montaje anidado, solo lectura, umount y tipos. |
| `mount` | 3 | Flags y cobertura de prefijos. |
| `tmpfs` | 7 | Crear, leer, escribir, sparse, truncate, readdir y errores. |
| `procfs` | 5 | Montaje, readdir, contenido estático, `EROFS` y VFS `ro`. |
| `devfs` | 6 | Árbol, modos, null/zero/full, random, consola, `ENXIO` y mutaciones. |
| `ext4` | 7 | Magic, geometría, offsets, extents y `mount_ro`. |
| `ext4_fs` | 3 | Adaptador de dispositivo, fallo de montaje tipado y mapeo de errores. |
| `btrfs` | 7 | Magic, geometría, offsets y `mount_ro`. |
| `overlay` | 12 | Lower RO, upper RW, whiteouts, copy-up, merge, directorios, errores y `RDONLY`. |
| `sysfs` | 1 | Nombre y `NotSupported`. |
| **Total** | **61** | |

Comandos:

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```

## 6. Qué no debe entrar

- `unsafe`: el crate declara `#![forbid(unsafe_code)]`. Las copias de
  usuario/kernel, page faults y MMIO pertenecen a `kernel-core`/`arch`.
- Crates externos: solo `kernel-abi`, `kernel-core` y la librería local
  `ext4-ro` (path) como dependencias; ningún crate de crates.io.
- `std` fuera de tests; el crate es `no_std` + `alloc`.
- `unwrap`/`expect`/`todo!`/`unimplemented!` fuera de tests; usa
  `KernelResult` y errores tipados.
- Lógica de syscalls, tabla de procesos, scheduler, credenciales o composición
  del kernel: eso vive en `kernel`.
- I/O de hardware, interrupciones, DMA o port I/O directo.
- Definiciones ABI de userspace (errno, flags, structs): viven en `kernel-abi`.
  Aquí se consumen, no se duplican.
- Política de montaje de userspace (`MS_*`): `MountFlags` es interno.

## 7. Límites de dependencia

```text
kernel-fs -> kernel-abi, kernel-core
```

- Prohibido depender de `kernel`, `kernel-drivers`, `kernel-net`, `kernel-gfx`,
  `kernel-user` o `kernel-tools`.
- Sin dependencias circulares entre crates; el grafo de `Cargo.toml` manda.
- `overlay.rs` (659) y `vfs.rs` (534) superan el límite blando de 600 pero
  siguen por debajo del duro de 800 del estándar 19 §2.1. El overlay ya separó
  sus tests a `src/overlay/tests.rs`; si crece (workdir, xattrs, opaque dirs)
  debe pasar a `src/overlay/` con `mod.rs`, `inode.rs`, `dir.rs` y `tests.rs`.
  `ext4_fs.rs` (347) se acerca al límite blando: si crece (symlinks, readlink,
  cache) debe pasar a `src/ext4/` con `mod.rs`, `device.rs`, `inode.rs` y
  `tests.rs`.
