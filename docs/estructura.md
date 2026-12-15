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
│   ├── tecnica/
│   │   ├── 01-arquitectura-y-vfs.md
│   │   ├── 02-filesystems.md
│   │   └── 03-errores-tests-limites.md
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
    ├── devfs/
    │   ├── mod.rs
    │   ├── nodes.rs
    │   ├── block.rs
    │   ├── links.rs
    │   ├── tests.rs
    │   └── tests/
    │       └── symlink.rs
    ├── cgroup2/
    │   ├── mod.rs
    │   ├── attr.rs
    │   ├── hooks.rs
    │   ├── inode.rs
    │   ├── state.rs
    │   ├── tests.rs
    │   └── tests/
    │       ├── attributes.rs
    │       ├── memory.rs
    │       ├── pids.rs
    │       └── tree.rs
    ├── ext4.rs
    ├── ext4_fs.rs
    ├── ext4_fs/
    │   ├── block_cache.rs
    │   ├── device.rs
    │   ├── error.rs
    │   ├── inode.rs
    │   ├── inode_cache.rs
    │   ├── meta.rs
    │   └── tests.rs
    ├── btrfs.rs
    ├── ninep.rs
    ├── ninep/
    │   ├── proto.rs
    │   ├── inode.rs
    │   └── tests.rs
    ├── overlay.rs
    ├── overlay/
    │   ├── copy.rs
    │   ├── links.rs
    │   ├── xattr.rs
    │   └── tests.rs
    └── sysfs/
        ├── mod.rs
        ├── catalog.rs
        ├── attr.rs
        ├── node.rs
        ├── uevent.rs
        ├── replay_tests.rs
        └── tests.rs
```

No hay carpeta `tests/` de integración: los tests de host viven dentro de cada
módulo, en `<modulo>/tests.rs` cuando el archivo principal se acerca al límite
de tamaño (`overlay`, `ninep`, `devfs`) o en `<modulo>/tests/<dominio>.rs`
cuando conviene separar un bloque de tests (`cgroup2` y `devfs`).

## 2. Responsabilidad por archivo

| Archivo | Líneas | Responsabilidad | API principal |
|---|---:|---|---|
| `lib.rs` | 60 | Declara los módulos y re-exporta la API pública. No contiene lógica. | Re-exports de `Vfs`, `MountFlags`, `Tmpfs`, `ProcFs`, `DevFs`, `Ext4`, `Btrfs`, `NinePFs`/`NinePInode`, `OverlayFs`/`OverlayConfig`, `SysFs` y los traits del VFS. |
| `vfs.rs` | 1982 | Objetos del VFS, contrato de inodo/fichero/filesystem y registro de montajes; identidad de caché, `cache_sharable`, `shared_writable`, `filesystem_id`/`relative_path`, hook de modificación y operaciones de nodo/metadatos/enlaces/xattrs con defaults. Además concentra la semántica de montaje: sobremontaje, bind (`MS_BIND`/`MS_REC`), `MS_REMOUNT`, `MS_MOVE` y `MNT_DETACH`. | `Inode`, `File`, `FileSystem`, `Mount`, `InodeFile`, `Vfs`, `CacheId`, `next_fs_id`, `set_modify_hook`, `DirEntry`, `StatFs`, `FileType`, bits `S_IF*`; getters `uid`/`gid`/`nlink`/`atime`/`mtime`/`ctime`, operaciones `mknod`/`symlink`/`hard_link`/`take_child`/`put_child`/`set_parent`/`rename`/`materialize_upper`/`set_mode`/`set_owner`/`set_times` y `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr`; `Vfs::mount`, `mount_fs`, `bind_mount`, `remount`, `move_mount`, `umount`, `umount_detach`. |
| `path.rs` | 211 | Normalización léxica de paths, join contra `cwd`, split padre/hijo y validación de nombres. | `normalize`, `resolve_at`, `split_parent`, `validate_name`, `MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`. |
| `mount.rs` | 387 | Flags de montaje, punto de montaje e identidad estable de cada montaje; bind/move sobre `MountPoint` y máscara mutable de flags. | `MountFlags` (incluye `MUTABLE`, `without`), `MountPoint`; `MountPoint::id` (`AtomicU64` monotónico, nunca 0), `bind_at`, `moved_to`, `set_flags`, `covers`, `path_covers`, `covering_mount` y `mount_id_for_path`. `Vfs::find_mount` elige el prefijo más largo. |
| `block.rs` | 200+ | Contrato de dispositivo de bloques síncrono y read-only; vistas de partición. | `BlockDevice`, `BLOCK_SIZE`, `PartitionDevice`, `SECTOR_SIZE`. |
| `partition.rs` | 500+ | Parser MBR/GPT con CRC32, protective MBR y límites. | `read_partitions`, `read_partitions_with_capacity`, `Partition`, `PartitionKind`. |
| `tmpfs.rs` | 1119 | Filesystem en RAM con directorios, ficheros, symlinks y FIFOs; metadatos mutables, hard links, rename vía take/put, `mknod` y xattrs `user.*`; locks por nodo, `fs_id`, `shared_writable = true`, hook de modificación y orden determinista en `readdir`. | `Tmpfs`, `Tmpfs::root`, `inode_count`, `fs_id`, `TMPFS_BLOCK_SIZE`, `TMPFS_MAX_FILE_SIZE`, `TMPFS_XATTR_BUDGET`. |
| `cpio_fs.rs` | 575 | Initramfs read-only indexado por prefijo: índice de `CpioEntrySpec`, inos deterministas, `cache_id` y `cache_sharable = true`. | `CpioFs::new(prefix, entries)`, `CpioFs::root`, `CpioEntrySpec`; `FileSystem`/`Inode` implementados. |
| `procfs.rs` | 1400+ | procfs con backend dinámico y fallback estático; solo escritura validada en `oom_score_adj`, `loginuid` y nodos sintéticos de login. | `ProcFs`, `ProcBackend`, `ProcProcess`, `ProcFdInfo`, `set_backend`, `clear_backend`; uptime/meminfo/mounts/pid/self/fd/fdinfo/maps, `loginuid`, `uid_map`, `limits`. |
| `devfs/mod.rs` | 216 | Punto de entrada de devtmpfs: documentación, constantes, `DeviceMeta` atómico, callbacks de consola, `DevFs`/`FileSystem` y re-exports de los submódulos. | `DevFs`, `set_console_io`, `ConsoleWrite`, `ConsoleRead`, `reset_symlinks`; re-exporta la API de `nodes.rs` y `block.rs`. |
| `devfs/nodes.rs` | 586 | Árbol fijo de nodos de carácter y directorios estáticos (`pts`, `shm`), registro dinámico de caracteres, `lookup`/`readdir`, mutaciones de directorio (`symlink`/`unlink`/`rmdir`) y validación de colisiones. | `register_char_device`, `unregister_char_device`, `char_device`, `char_device_names`, `reset_char_devices`, `fixed_device_numbers`, `char_device_numbers`; nodos `null`, `zero`, `full`, `random`, `urandom`, `console`, `tty`, `ttyS0`, `tty1`, `ptmx`, `pts/`, `shm`, `S_IFCHR`, `S_IFDIR` y `S_IFLNK`. |
| `devfs/block.rs` | 266 | Registro global de dispositivos de bloque, inodos `BlockInode` con E/S por sectores y números sintéticos para procfs/sysfs. | `register_block_device`, `unregister_block_device`, `block_device`, `block_device_names`, `block_device_numbers`, `block_device_size`, `reset_block_devices`; `S_IFBLK \| 0o660`. |
| `devfs/links.rs` | 227 | Tabla global de symlinks dinámicos: `SymlinkInode` (`S_IFLNK \| 0o777`, `size()` = target, `read` del payload), validación de target, colisiones con los otros registros, poda de directorios desaparecidos y reset. | `reset_symlinks`; helpers internos usados por `nodes.rs` y `block.rs` (`symlink`/`read`/`unlink`/`rmdir` llegan por el trait `Inode`). |
| `devfs/tests.rs` + `devfs/tests/symlink.rs` | 684 + 373 | Tests de host: helpers y 19 tests base de devtmpfs; `symlink.rs` añade 7 tests de symlinks (creación, payload/metadatos, follow/nofollow y cadenas en el VFS, colisiones en ambos sentidos, validación de nombres/targets, poda en directorios dinámicos, `unlink`/`rmdir` y reset). | 26 tests. |
| `cgroup2/mod.rs` | 47 | Punto de entrada del módulo: declara los submódulos internos y re-exporta la API pública. No contiene lógica. | `Cgroup2Fs`, `set_process_hooks`, `clear_process_hooks`, `CurrentPid`, `PidExists`, `CONTROLLERS`. |
| `cgroup2/attr.rs` | 471 | Inventario de atributos v2 (`cgroup.*`, `memory.*`, `pids.*`): nombres, inodos sintéticos, payloads, lectura de límites y validación de escrituras. | `Attr` (privado), `CONTROLLERS`; `content`/`write` usados por los inodos. |
| `cgroup2/hooks.rs` | 35 | Callbacks globales de PID instalados por el kernel: lectura del PID actual y validación de existencia. | `CurrentPid`, `PidExists`, `set_process_hooks`, `clear_process_hooks`. |
| `cgroup2/inode.rs` | 354 | Inodos del VFS de la jerarquía: directorios, atributos, `mkdir`/`rmdir`, `readdir`, metadatos y montaje. | `Cgroup2Fs`; `FileSystem`/`Inode` implementados. |
| `cgroup2/state.rs` | 186 | Árbol en memoria y estado por nodo: `subtree_control`, freezer, límites `memory.*`/`pids.*`, PIDs deduplicados, `populated` y contadores derivados. | `State`, `Inner`, `DirNode`, `Limits`, `UNLIMITED`. |
| `cgroup2/tests.rs` + `cgroup2/tests/` | 762 | Tests de host: helpers y módulos `attributes`, `memory`, `pids` y `tree`. | 16 tests. |
| `ext4.rs` | 509 | Estructuras on-disk de ext4, validación de geometría y sonda de montaje. | `Ext4Superblock`, `Ext4Inode`, `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`, `probe`, `mount_ro`, `Ext4`. |
| `ext4_fs.rs` | 168 | Fachada del adaptador VFS sobre `libs/ext4-ro`: monta el parser, expone `Ext4Fs` (`FileSystem`, `statfs`), `root`/`fs_id`/`is_writable` y los módulos de caché, inodo, dispositivo y metadatos. | `Ext4Device` (re-export), `Ext4Fs`, `Ext4Fs::new`, `root`; `FileSystem` implementado. |
| `ext4_fs/device.rs` | 84 | `Ext4Device`: adaptador a `ext4_ro::BlockDevice`/`WritableBlockDevice` con una caché de bloques por montaje; `write_blocks` invalida el rango escrito y `barrier` reenvía `flush`. | `Ext4Device::new`, `Ext4Device::with_cache` (solo tests). |
| `ext4_fs/block_cache.rs` | 521 | Caché directa de 512 bloques de 4 KiB (2 MiB), read-ahead de 8 bloques (32 KiB) con fallback a un bloque, invalidación por rango y contadores; tests (6) de aciertos, prefetch, sub-bloques, fallback e invalidación. | `BlockCache`, `BlockCacheStats`, `CACHE_BLOCK_SIZE`, `DEFAULT_CACHE_ENTRIES`, `DEFAULT_PREFETCH_BLOCKS` (privados del módulo). |
| `ext4_fs/inode.rs` | 427 | `Ext4Inode`: implementa `Inode` sobre el parser; `read` usa la instantánea del `InodeSlot`, `write`/`truncate` actualizan el slot y notifican el page cache, y los getters aplican los overrides de metadata. | `Ext4Inode` (privado); `Inode` implementado. |
| `ext4_fs/inode_cache.rs` | 194 | Tabla de slots de inodo por montaje, compartidos por los handles vivos: `InodeSlot` con `ext4_ro::Inode`+`AtomicU64` de tamaño, refresco en `lookup`/mutaciones y retirada al soltar el último handle; tests (3). | `InodeCache`, `InodeSlot`, `new_cache`, `acquire`, `store`, `release` (privados del módulo). |
| `ext4_fs/meta.rs` | 189 | Tabla compartida de overrides de metadatos por inodo (`MetaOverrides = Arc<SpinLock<BTreeMap<u32, MetaOverride>>>`) y helpers puros de merge; sin persistencia en disco. Tests unitarios (3). | `new_table`, `merge_mode`, `effective_*`, `set_mode`/`set_owner`/`set_times` (privados del módulo). |
| `ext4_fs/error.rs` | 56 | Traducción de `ext4_ro::Error`, `WriteError` y errores de bloque a `KernelError`. | `map_error`, `map_write_error`, `map_device_error` (privados del módulo). |
| `ext4_fs/tests.rs` | 599 | Tests host del adaptador: dispositivo y caché (aciertos, read-ahead, invalidación), modos de montaje, mapeo de errores, imagen ext4 sintética con lookup real, overrides persistentes, aislamiento entre montajes, `EROFS`, dispositivo intacto, lecturas cacheadas y coherencia entre handles tras `write`/`truncate`. | 15 tests. |
| `btrfs.rs` | 336 | Superbloque btrfs, validación de geometría y sonda de montaje. | `BtrfsSuperblock`, `probe`, `mount_ro`, `Btrfs`. |
| `ninep.rs` | 126 | Fachada del cliente 9P2000.L read-write: `NinePFs`, el canal inyectable y el `FileSystem` (`mount`, `statfs` y `sync`). Re-exporta `NinePInode`, `Qid` y `MAX_MSIZE`. | `NinePFs::new`, `root`, `fs_id`, `msize`, `tag`; `NinePChannel`; `FileSystem` implementado. |
| `ninep/proto.rs` | 847 | Protocolo 9P2000.L: negociación, reader/writer, `TempFid`, `Tgetattr`/`Tsetattr`, `Twalk`/`Tlopen`/`Tread`/`Treaddir`, `Tlcreate`/`Tmkdir`/`Tmknod`/`Tsymlink`/`Treadlink`, `Tlink`/`Trenameat`/`Tunlinkat`, `Twrite` (troceado a `msize - 23`), `Tfsync`, clunk y mapeo de `Rlerror`. | `MAX_MSIZE`, `Qid`; `NinePState`; `Attr`; usado por `inode.rs`. |
| `ninep/inode.rs` | 444 | `NinePInode`: metadatos desde `Tgetattr`, `lookup`/`readdir`/`read`, mutaciones de namespace y datos, `rename` nativo y `filesystem_id`/`relative_path` para el VFS. | `NinePInode`; `Inode` implementado (xattrs `NotSupported`). |
| `ninep/tests.rs` | 1510 | Tests host con `MockChannel`: handshake, `msize`, attach/walk, read/readdir, create/write/truncate, mkdir/mknod/symlink/readlink, hard link/rename, setattr, fsync, errores y respuestas malformadas. | 22 tests. |
| `overlay.rs` | 767 | Overlay read/write sobre lower RO + upper RW: `OverlayInode`, `OverlayDir`, whiteouts, getters efectivos y coordinación del copy-up. | `OverlayConfig`, `OverlayFs::new(lower, upper, work)`, `WHITEOUT_PREFIX`, `LOWER_INO_FLAG`; `FileSystem`/`Inode` implementados. |
| `overlay/copy.rs` | 139 | Copy-up de datos, symlinks, metadatos y xattrs del lower al upper, con rollback de la entrada parcial. | `copy_up`, `copy_owner_and_times`; usado por `links.rs` y por las mutaciones. |
| `overlay/links.rs` | 142 | Hard links, `take_child`/`put_child` (rename) y `set_parent`: materialización del target, comprobación de `cache_id` y restauración de whiteouts. | `hard_link`, `take_child`, `put_child`, `set_parent`. |
| `overlay/xattr.rs` | 43 | Xattrs del overlay: lectura del backing efectivo y mutaciones con copy-up. | `get_xattr`, `set_xattr`, `list_xattrs`, `remove_xattr`. |
| `overlay/tests.rs` | 1234 | Tests de host del overlay con tres `Tmpfs`. | Merge, whiteouts, copy-up, symlinks, metadatos, xattrs, hard links, rename, rollback, directorios, errores y `RDONLY`. |
| `sysfs/` | 2593 | `mod.rs` (montaje y re-exports), `catalog.rs` (clases e inventario vivo de block, con los cinco tty del replay), `attr.rs` (dev/uevent/subsystem y extras), `node.rs` (árbol, inodos, symlinks de clase y `/sys/dev`), `uevent.rs` (validación de `uevent` y hook `set_uevent_hook`), `replay_tests.rs` (DEVPATH canónico y eventos sobre la clase symlink) y `tests.rs` (20 tests + 4 de `uevent.rs` + 2 de `replay_tests.rs` = 26). | `SysFs`, `Uevent`, `UeventAction`, `UeventHook`, `set_uevent_hook`, `clear_uevent_hook`; publica tty, block, net e input con `/sys/class/...` y `/sys/dev/...` como symlinks, atributos y `uevent` escribible. |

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
│   └── submódulos internos: nodes, block, links
├── cgroup2 ─────> vfs, mount, kernel-core (sync)
│   └── submódulos internos: attr, hooks, inode, state
├── block ───────> kernel-core (KernelResult)
├── ext4 ────────> vfs, mount
├── ext4_fs ─────> vfs, mount, block, ext4-ro
├── btrfs ───────> vfs, mount
├── ninep ───────> vfs, mount, path, kernel-core (sync)
│   └── submódulos internos: proto, inode, tests
├── overlay ─────> vfs, mount, path, kernel-core (sync)
│   └── overlays internos: copy, links, xattr
└── sysfs ───────> vfs, mount, kernel-core (SpinLock del hook)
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
   trait `block::BlockDevice` con el parser y construye `Ext4Inode`;
   `ext4_fs/meta.rs` guarda los overrides de metadata en memoria y
   `ext4_fs/error.rs` concentra el mapeo de errores.

### Cambios en overlay

1. Coloca la operación en el módulo que le corresponde: visibilidad/merge en
   `overlay.rs`, copy-up en `overlay/copy.rs`, enlaces y rename en
   `overlay/links.rs` y xattrs en `overlay/xattr.rs`. Mantén las reglas de
   visibilidad: whiteout `.wh.<name>` primero, upper después y fallback a
   lower.
2. Si la operación muta un fichero lower, haz copy-up de datos, metadatos y
   xattrs antes de escribir; si afecta a un directorio, crea la cadena de
   padres upper con modo, owner y tiempos del lower. El rename de directorios
   sigue devolviendo `EXDEV` y los alias lower no copiados no se unifican.
3. Los tests van en `overlay/tests.rs` con tres `Tmpfs` (lower, upper, work),
   cubriendo `RDONLY`, `ENOENT`, `EISDIR`/`ENOTDIR`, `EXDEV` y el estado del
   árbol upper (whiteouts y rollback incluidos).
4. Los módulos `copy.rs`, `links.rs` y `xattr.rs` ya separan el driver por
   responsabilidad; no devuelvas esa lógica al archivo principal. Si un módulo
   nuevo crece, añade otro submódulo en `src/overlay/` y actualiza esta tabla.

### Cambios en 9p

1. La fachada vive en `ninep.rs`, el protocolo en `ninep/proto.rs` y los inodos
   en `ninep/inode.rs`; el transporte es un `NinePChannel` inyectable. No metas
   PCI, DMA ni polling en este crate: eso pertenece a
   `kernel/src/virtio_9p.rs`.
2. Cualquier mensaje nuevo debe validar longitudes y tipos antes de leer,
   devolver `Corrupted` ante truncamientos y cerrar el fid temporal aunque la
   operación falle. `msize` se acota a `MAX_MSIZE` (8192); `Twrite` se trocea a
   `msize - 23` y `Tread` a `msize - 11`.
3. El cliente es read-write: cubre create/mkdir/mknod (REG/FIFO), unlink/rmdir,
   symlink/readlink, hard links, rename (`Trenameat`), write/truncate,
   metadatos y `Tfsync`. Los xattrs siguen en `NotSupported`; si se añaden,
   empieza por `Tgetxattr`/`Tsetxattr` y amplía el `MockChannel` y los tests de
   error.
4. `rename` debe seguir usando `Trenameat` y `filesystem_id` para `EXDEV`; los
   handles construidos antes del rename conservan la ruta antigua, así que
   documenta esa semántica y no añadas dentry cache sin revisarla.
5. Los tests van en `ninep/tests.rs` con un `MockChannel`; el smoke real es
   `9p-smoke.py`, que verifica el share en el host tras QEMU.

### Nueva operación del VFS

1. Añade el método al trait correspondiente en `vfs.rs` (`Inode`, `File`,
   `FileSystem` o `Mount`) con implementación por defecto
   `Err(KernelError::NotSupported)` si es opcional. Los getters de metadata
   nuevos deben tener default (`0/0/1/cero`) para no romper drivers read-only.
2. Implementa el método en los drivers que lo soporten (`tmpfs`, `procfs`,
   `devfs` o un FS nuevo). `rename`/`link` de alto nivel se componen en el
   kernel con `take_child`/`put_child`; el driver solo debe mantener `nlink` y
   el padre cacheado.
3. Añade el caso de error esperado (`ENOTDIR`, `EISDIR`, `EROFS`, `EPERM`,
   etc.) y un test en el módulo que corresponda.

### Cambios en cgroup2

1. `cgroup2/mod.rs` solo declara y re-exporta; la lógica vive en `attr.rs`
   (nombres, payloads y validación), `state.rs` (árbol y límites por nodo),
   `inode.rs` (VFS, `mkdir`/`rmdir` y montaje) y `hooks.rs` (callbacks de PID).
2. Para añadir un atributo, crea la variante en `Attr`, actualiza `name`,
   `from_name`, `index`, `content` y `write`, y añade el caso a los tests de
   `cgroup2/tests/`. `ATTR_INO_STRIDE` reserva 32 inodos por directorio; si se
   supera, amplía la constante.
3. Los límites se guardan con `u64::MAX` para `max`; las escrituras aceptan
   `max` o dígitos decimales y devuelven `EINVAL` en otro caso. Los atributos
   de solo lectura devuelven `EROFS`. No hay controladores reales: current,
   stat y events son constantes de laboratorio y los límites no se aplican.
4. Los PIDs escritos en `cgroup.procs` se guardan deduplicados por nodo;
   `cgroup.threads` solo se valida. No hay notificación de salida de procesos:
   las entradas viven hasta el `rmdir` del nodo, que no falla por tener PIDs
   registrados. `populated` es recursivo en nodos no raíz y la raíz conserva el
   valor histórico 2.

### Cambios en sysfs

1. El árbol se define en `node.rs` (`Node`, `lookup`, `readdir`, inodos y
   symlinks); los atributos y su contenido en `attr.rs`; el inventario de
   clases y el snapshot vivo de block en `catalog.rs`; la validación de
   `uevent` y el hook en `uevent.rs`.
2. Los dispositivos se publican en `/sys/devices/virtual/<class>/<device>` y
   `/sys/class/<class>/<device>` es un symlink relativo a esa ruta canónica.
   Mantén ambos rangos de inodos separados (dispositivos y symlinks de clase) y
   actualiza `inodes_are_unique_and_stable_across_both_views`.
3. Solo `Attribute::Uevent` admite `write`/`truncate`; el resto de atributos y
   operaciones de namespace devuelven `EROFS`. Un test de escritura de `uevent`
   debe tomar `sysfs::uevent::TEST_LOCK` para no interferir con el hook global.
   `replay_tests.rs` fija el contrato con `kernel/src/net/uevent.rs`: cada nodo
   tty del replay debe existir en `/sys/devices/virtual/tty/<name>` y su
   symlink de clase debe resolver al mismo inodo.
4. Para conectar la re-emisión al netlink del kernel, registra el hook con
   `set_uevent_hook` desde `kernel/src/net/uevent.rs`; kernel-fs no depende de
   `kernel-net`.

### Nuevo nodo especial

- **devtmpfs (carácter)**: añade la entrada a la tabla `NODES` de
  `devfs/nodes.rs`; si el comportamiento es nuevo, amplía `DevKind` y los
  `match` de `read`/`write`.
- **devtmpfs (bloque)**: no toques `NODES`; usa
  `register_block_device(name, Arc<dyn BlockDevice>, size_bytes, read_only)` y
  `unregister_block_device` en `devfs/block.rs`. Mantén la lectura alineada a
  512 bytes, el modo `S_IFBLK | 0o660`, el `readdir` dinámico y la validación de
  nombres y colisiones con caracteres, fijos y symlinks. No hay major/minor
  reales ni hotplug.
- **devtmpfs (symlink)**: la tabla y el inodo viven en `devfs/links.rs`; la
  creación, `unlink` y `rmdir` se exponen en `DevDirectory` (`devfs/nodes.rs`).
  Valida simétricamente colisiones con fijos, caracteres, bloque y symlinks,
  mantén el target acotado a `MAX_PATH_LEN`, poda enlaces bajo directorios
  dinámicos al retirarlos y usa `reset_symlinks()` en tests nuevos.
- **procfs**: añade la constante de contenido y la entrada a `ROOT_FILES` o
  `PROCESS_FILES` en `procfs.rs`. Si el contenido deja de ser estático, crea un
  `Inode` propio en vez de escribir en el `Tmpfs` privado.
- **flags o tipos nuevos**: van a `kernel-abi`, no a este crate.

### Nuevo flag de montaje

Añade la constante a `MountFlags` en `mount.rs` y, si el flag puede cambiar con
`MS_REMOUNT`, inclúyelo en `MountFlags::MUTABLE`. Son flags internos del kernel,
no los `MS_*` del ABI de userspace; la traducción desde `mount(2)` se hace en
`kernel`. Los flags de bind/move/propagación no son per-mount: viven en el ABI y
se consumen en `kernel/src/vfs.rs`.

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
| `vfs` | 30 | Resolución, symlinks y chroot, montaje anidado, solo lectura, sobremontaje, bind de directorio/fichero y recursivo, `MS_REMOUNT`/`MS_MOVE`, umount normal y detach, identidad de caché y snapshots. |
| `mount` | 9 | Flags y máscara mutable, cobertura de prefijos, IDs únicos, montajes anidados, bind/move y `path_covers`. |
| `block` | 8 | CRC32, lectura por sectores/bloques, `PartitionDevice`, escritura y límites. |
| `partition` | 13 | MBR/GPT válidos, protective MBR, CRC, capacidad y errores. |
| `tmpfs` | 17 | Crear, leer, escribir, sparse, truncate, readdir, errores, `cache_id`, `shared_writable`/`cache_sharable`, `mknod` de ficheros/FIFOs y xattrs; el contrato de symlink/hard link/rename se cubre desde el VFS del kernel. |
| `cpio_fs` | 8 | Índice por prefijo, inos deterministas, `cache_id` y `EROFS`. |
| `procfs` | 21 | Backend dinámico, `self`, readlink, fallback, offsets, `EROFS`, VFS `ro`, `fdinfo`, nodos de login (`loginuid`, `uid_map`, `limits`) y `proc_sys`. |
| `devfs` | 26 | Árbol, modos, null/zero/full, random, consola, `ENXIO`, mutaciones, registro de bloque y de carácter anidado, lectura por sectores, `EROFS`, validación de nombres y metadata mutable (`set_mode`/`set_owner`) en nodos fijos, dinámicos, bloque y directorios; 7 tests de symlinks (creación, payload, follow/nofollow y cadenas en el VFS, duplicados y colisiones, nombres/targets inválidos, poda en directorios dinámicos, `unlink`/`rmdir` y reset). |
| `devpts` | 4 | Montaje por VFS, `ptmx`/esclavos, deferencia a la capa PTY y mutaciones `EROFS`. |
| `char` | 2 | Tokens de mapping (retain/release por página) y validación de nombres. |
| `ext4` | 7 | Magic, geometría, offsets, extents y `mount_ro`. |
| `ext4_fs` | 27 | Adaptador de dispositivo y caché de bloques (6 tests en `block_cache`), inodo cacheado (3 tests en `inode_cache`), overrides de metadata (3 tests en `meta`), modos de montaje, mapeo de errores, imagen ext4 sintética con lookup real, aislamiento entre montajes, `EROFS`, dispositivo sin cambios y coherencia tras `write`/`truncate`. |
| `btrfs` | 7 | Magic, geometría, offsets y `mount_ro`. |
| `ninep` | 22 | Handshake, `msize`, attach, walk, read/readdir, create/write/truncate, mkdir/mknod/symlink/readlink, hard link/rename, setattr, fsync, clunk en error, `Rlerror`, respuestas malformadas y versión no soportada. |
| `overlay` | 39 | Lower RO, upper RW, whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links, rename de ficheros, rollback, merge, directorios, errores y `RDONLY`. |
| `sysfs` | 26 | Clases tty/block/net/input, symlinks de clase y `/sys/dev/{char,block}`, atributos, escritura de `uevent` con validación y hook, `EROFS`, inodos únicos, VFS y replay canónico de todos los tty. |
| `cgroup2` | 16 | Inventario de atributos, límites `memory.*`/`pids.*` por nodo, validación `max`/dígitos, `EINVAL`/`EROFS`, PIDs deduplicados, `populated` recursivo, hooks y montaje por VFS. |
| **Total** | **287** | |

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
- `ninep/proto.rs` (847), `tmpfs.rs` (1119), `vfs.rs` (1982) y `overlay.rs`
  (767) superan el límite blando de 600; `ninep/proto.rs`, `tmpfs.rs` y
  `vfs.rs` están por encima del duro de 800 y deben dividirse por
  responsabilidad al tocarlos: `ninep/proto/{wire,reader,messages}.rs`,
  `tmpfs/{nodes,meta,links,xattr}.rs` y, para el VFS, separar el registro de
  montajes (`vfs/{ops,mounts}.rs`) cuando vuelva a crecer. `devfs` ya está
  dividido en `src/devfs/`: `mod.rs` (216), `nodes.rs` (586), `block.rs` (266),
  `links.rs` (227), `tests.rs` (684) y `tests/symlink.rs` (373); todos quedan
  por debajo del límite duro y solo `tests.rs` supera ligeramente el blando.
  `ninep.rs`
  (126) es solo la fachada y `ninep/inode.rs` (444) queda por debajo del blando;
  `ninep/tests.rs` (1510) es un archivo de tests y sigue el mismo criterio que
  `overlay/tests.rs`. El overlay ya separó `copy.rs`, `links.rs`, `xattr.rs` y
  `tests.rs`; mantén las operaciones nuevas en el módulo correspondiente.
  `ext4_fs.rs` (168) ya está dividido en `ext4_fs/`: `device.rs` (84),
  `block_cache.rs` (521), `inode.rs` (427), `inode_cache.rs` (194),
  `meta.rs` (189), `error.rs` (56) y `tests.rs` (599); todos quedan por debajo
  del límite duro y solo `tests.rs` supera ligeramente el blando. Mantén la
  caché de bloques en `block_cache.rs` y la de inodos en `inode_cache.rs`.
  `cgroup2.rs` (711) se dividió en `src/cgroup2/` (`mod.rs` 47, `attr.rs` 471,
  `hooks.rs` 35, `inode.rs` 354, `state.rs` 186 y tests en `tests.rs` más
  `tests/`); todos los archivos quedan por debajo del límite blando. Mantén
  `mod.rs` limitado a declaraciones y re-exportaciones.
