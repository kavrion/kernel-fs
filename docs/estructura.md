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
│   ├── 01-proposito.md
│   ├── 02-interfaz-publica.md
│   ├── 03-estado.md
│   ├── 04-build-y-testing.md
│   ├── 05-roadmap.md
│   ├── 06-licencia-y-referencias.md
│   ├── tecnica.md
│   ├── tecnica/
│   │   ├── 01-arquitectura-y-vfs.md
│   │   ├── 02-filesystems.md
│   │   └── 03-errores-tests-limites.md
│   └── estructura.md
└── src/
    ├── lib.rs
    ├── vfs/
    │   ├── mod.rs            # declaraciones y re-exports
    │   ├── node.rs           # Inode, FileType, CacheId, ModifyHook, S_IF*
    │   ├── file.rs           # File, FileSystem, InodeFile, Mount, StatFs
    │   ├── permissions.rs    # Credentials, AccessMode, InodeMeta, DAC POSIX
    │   ├── walk.rs           # walk_mount(_nofollow)(_as), walk_path, chroot
    │   ├── registry.rs       # Vfs sobre MountNamespace y variantes *_as
    │   ├── tests.rs
    │   └── tests/
    │       ├── walk.rs
    │       ├── permissions.rs
    │       └── mount_api.rs
    ├── path.rs
    ├── mount.rs              # MountFlags, MountPoint, fachada
    ├── mount/
    │   ├── attrs.rs          # MOUNT_ATTR_*, MountAttrUpdate
    │   ├── namespace.rs      # MountNamespace, registry, initial, unshare, propagación
    │   ├── tree.rs           # DetachedMountTree, OpenTree
    │   └── tests.rs
    ├── block.rs
    ├── partition.rs
    ├── tmpfs/
    │   ├── mod.rs
    │   ├── node.rs
    │   ├── inode.rs
    │   ├── options.rs
    │   ├── tests.rs
    │   └── tests/
    │       ├── options.rs
    │       └── size.rs
    ├── cpio_fs.rs
    ├── devpts.rs
    ├── procfs.rs
    ├── procfs/sysctl.rs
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
    │       ├── tree.rs
    │       ├── events.rs
    │       └── cpu.rs
    ├── ext4.rs
    ├── ext4_fs.rs
    ├── ext4_fs/
    │   ├── block_cache/
    │   │   ├── mod.rs
    │   │   └── tests.rs
    │   ├── device.rs
    │   ├── dir_cache.rs
    │   ├── error.rs
    │   ├── inode.rs
    │   ├── inode_cache.rs
    │   ├── meta.rs
    │   └── tests.rs
    ├── vfat/
    │   ├── mod.rs
    │   ├── dir.rs
    │   ├── name.rs
    │   ├── inode.rs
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
        ├── input.rs
        ├── net.rs
        ├── attr.rs
        ├── node.rs
        ├── uevent.rs
        ├── input_tests.rs
        ├── net_tests.rs
        ├── replay_tests.rs
        ├── tpm_tests.rs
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
| `vfs/mod.rs` | 34 | Declara los submódulos de `vfs/`, re-exporta la API pública (incluidos los helpers de permisos y `walk_*`) y declara los tests. | Re-exports de `Inode`, `File`, `FileSystem`, `InodeFile`, `Mount`, `Vfs`, `DirEntry`, `StatFs`, `CacheId`, `set_modify_hook`, `Credentials`, `AccessMode`, `InodeMeta`, `check_*`, `walk_mount*`. |
| `vfs/node.rs` | 469 | Contrato `Inode` (lectura, `readdir_cached`, metadatos, mutaciones, xattrs con defaults), `FileType`, bits `S_IF*`, identidad de caché, `CacheId`, `next_fs_id` y `ModifyHook`. | `Inode`, `InodeRef`, `DirEntry`, `FileType`, `CacheId`, `ModifyHook`, `set_modify_hook`, `S_IF*`. |
| `vfs/file.rs` | ~240 | `FileSystem` (`mount`, `mount_with_data`, `statfs`, `sync`), `InodeFile` (offset + flags), `Mount` y `StatFs`. | `File`, `FileSystem`, `InodeFile`, `Mount`, `StatFs`. |
| `vfs/permissions.rs` | 575 | DAC POSIX: `Credentials` (fsuid/fsgid, hasta 32 grupos, capabilities), `AccessMode`, `InodeMeta` (modo/uid/gid) con owner/group/other, root/`CAP_DAC_OVERRIDE`/`CAP_DAC_READ_SEARCH` (execute bits obligatorios), sticky (`S_ISVTX` + `CAP_FOWNER`) y helpers `check_open`/`check_create`/`check_write`/`check_truncate`/`check_delete`/`check_rename`; tests inline (7). | `Credentials`, `AccessMode`, `InodeMeta`, `MAX_GROUPS`, `ALL_CAPABILITIES`, `S_ISVTX`, `check_access`, `check_open`, `check_create`, `check_write`, `check_truncate`, `check_sticky_delete`, `check_delete`, `check_rename`, `open_access_mode`, `may_access`. |
| `vfs/walk.rs` | 469 | Path walk con symlinks, chroot lógico y anclaje de targets absolutos; fast path lineal sin allocaciones de componentes para paths absolutos sin symlinks ni `.`/`..`; variantes con credenciales (`walk_mount_as`, `walk_mount_nofollow_as`) que validan permiso `X` de directorios. | `walk_mount`, `walk_mount_as`, `walk_mount_nofollow`, `walk_mount_nofollow_as`, `walk_path` (interno). |
| `vfs/registry.rs` | 502 | `Vfs` sobre `MountNamespace`: montajes, resolución (`resolve*`, `*_as`), `open_as`/`create_as`/`mkdir_as`/`unlink_as`/`rmdir_as`/`parent_as`, snapshots de montaje (`mount_snapshot`, `mount_snapshot_absolute`) y helpers de acceso/permiso. | `Vfs` (todas las variantes `*_as`), `check_access`, `may_access`. |
| `vfs/tests.rs` + `vfs/tests/{walk,permissions,mount_api}.rs` | 14 + 16 + 4 + 4 | Tests base del VFS, walk/resolución, permisos DAC y namespaces/atributos/árboles de montaje. | 45 tests. |
| `path.rs` | 316 | Normalización léxica de paths con fast path para absolutos ya canónicos (`is_normalized_absolute`), join contra `cwd`, split padre/hijo y validación de nombres. | `normalize`, `resolve_at`, `split_parent`, `validate_name`, `is_normalized_absolute`, `MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`. |
| `mount.rs` | ~277 | Flags de montaje, `MountPoint` e identidad estable de cada montaje; fachada de `mount/`. | `MountFlags`, `MountPoint`, `MountPoint::id`, `bind_at`, `moved_to`, `set_flags`, `covers`, `path_covers`, `covering_mount`, `mount_id_for_path`; re-exports de `mount/`. |
| `mount/attrs.rs` | ~283 | Traducción y validación de `MOUNT_ATTR_*` para `fsmount`/`mount_setattr`: atime, máscaras disjuntas, `IDMAP` y bits desconocidos rechazados, `NOSYMFOLLOW` aceptado e ignorado. | `MountAttrUpdate`, `validate_mount_attrs`, `flags_from_mount_attrs`, `apply_mount_attr_update`. |
| `mount/namespace.rs` | ~423 | `MountNamespace` clonable con tabla plana (último gana), `mount`/`mount_fs(_with_data)`, bind recursivo, remount, move, umount, detach, atributos recursivos y propagación validada no-op; registro del namespace inicial y `unshare`. | `MountNamespace`, `MountNamespaceRegistry`, `MountPropagation`, `initial_namespace`, `install_initial_namespace`, `set_initial_namespace`, `unshare_mount_namespace`. |
| `mount/tree.rs` | ~169 | `open_tree`: referencia o `DetachedMountTree` aislado (raíz `/`), `clone_mount_tree` con `recursive`, `attach_mount_tree` con remapeo de paths e IDs nuevos. | `OpenTree`, `DetachedMountTree`. |
| `mount/tests.rs` | 15 | Tests de `MountPoint`/flags, cobertura, IDs, bind/move, namespace clonado... | 15 tests. |
| `block.rs` | 200+ | Contrato de dispositivo de bloques síncrono y read-only; vistas de partición. | `BlockDevice`, `BLOCK_SIZE`, `PartitionDevice`, `SECTOR_SIZE`. |
| `partition.rs` | 500+ | Parser MBR/GPT con CRC32, protective MBR y límites. | `read_partitions`, `read_partitions_with_capacity`, `Partition`, `PartitionKind`. |
| `tmpfs/mod.rs` | 175 | Fachada de tmpfs: construcción con opciones, `root`, `fs_id`, `inode_count`, `size_limit`, `used_bytes`, `FileSystem` (`mount`, `mount_with_data`, `statfs`). | `Tmpfs`, `TmpfsMountOptions`, `parse_mount_options`, `parse_octal_mode`, `parse_size`, `TMPFS_DEFAULT_ROOT_MODE`, `TMPFS_BLOCK_SIZE`, `TMPFS_MAX_FILE_SIZE`, `TMPFS_XATTR_BUDGET`. |
| `tmpfs/node.rs` | 520 | Nodo `TmpInode`, `NodeData`, `TmpFile` (longitud lógica `len` y páginas de 4 KiB en `BTreeMap` con `read_at`/`write_at`/`truncate_backing`, asignación fallible por página), `FileMeta` (timestamps de reloj de pared vía `wall_clock_timespec`), `TmpAccounting` (usado/límite atómicos), `readdir_snapshot` con generación y snapshot `Arc<Vec<DirEntry>>`, marcas `touch_modified` (invalidan el snapshot) y constantes de inodo/`TMPFS_UNLIMITED`. | Internos; `TMPFS_UNLIMITED`, `TmpAccounting`. |
| `tmpfs/inode.rs` | 597 | Implementación de `Inode` sobre tmpfs: crear/leer/escribir con `TmpFile` disperso (lectura con ceros sintetizados, `write`/`truncate` con reserva lógica y materialización diferida), `set_times`, `set_mode`/`set_owner`, enlaces y mutaciones de directorio; truncate/fallocate, symlink/hard_link/rename vía take/put, `mknod` de REG/FIFO/char/block/socket con `dev_t`, xattrs `user.*` con presupuesto, contabilidad y `EFBIG`/`ENOSPC`. | `Inode` implementado. |
| `tmpfs/options.rs` | 176 | Parseo de `mode=` (octal ≤ `0o7777`) y `size=` (dígitos + sufijo K/M/G binario, case-insensitive), ignorando opciones desconocidas, con `EINVAL` en valores inválidos; tests inline. | `TmpfsMountOptions`, `parse_mount_options`, `parse_octal_mode`, `parse_size`, `TMPFS_DEFAULT_ROOT_MODE`. |
| `tmpfs/tests.rs` + `tmpfs/tests/{options,size}.rs` | 22 + 7 + 5 (+4 inline en options.rs y node.rs) | Tests base de tmpfs, opciones de montaje, contabilidad de tamaño (`with_mount_data`, `used_bytes`, `ENOSPC`, `EFBIG`, liberación al truncar/borrar/hard links), truncado disperso de 64 MiB sin materializar, `TmpFile` bajo demanda y timestamps con reloj avanzado (`wall_clock_timespec`, create/write/truncate/set_times y directorios). | 38 tests. |
| `cpio_fs.rs` | 575 | Initramfs read-only indexado por prefijo: índice de `CpioEntrySpec`, inos deterministas, `cache_id` y `cache_sharable = true`. | `CpioFs::new(prefix, entries)`, `CpioFs::root`, `CpioEntrySpec`; `FileSystem`/`Inode` implementados. |
| `procfs.rs` | ~1610 | procfs con backend dinámico y fallback estático; escritura validada en `oom_score_adj`, `loginuid`, nodos sintéticos de login y `proc_sys` (hostname/domainname y `net/ipv4/ping_group_range` vía `ProcBackend`; `ostype`/`osrelease`/`version` e `/proc/version` desde `kernel_abi::identity`); `/proc/<pid>/status` incluye `CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb` en hex de 16 dígitos desde `ProcProcess`; `/proc/<pid>/ns/{mnt,uts}` visibles en `lookup`/`readdir` como symlinks mágicos resueltos por `kernel` en la resolución de paths y `access`. | `ProcFs`, `ProcBackend` (incluye `hostname`/`domainname`/`set_hostname`/`set_domainname`, `ping_group_range`/`set_ping_group_range` y `cgroup_for(pid)` con default al raíz), `ProcProcess` (con los cinco conjuntos de capabilities), `ProcFdInfo`, `set_backend`, `clear_backend`; uptime/meminfo/mounts/pid/self/fd/fdinfo/maps/ns, `loginuid`, `uid_map`, `limits`, `cgroup`. |
| `procfs/sysctl.rs` | ~430 | Árbol `/proc/sys`: `kernel/{hostname,domainname,ostype,osrelease,version,cap_last_cap,random/boot_id}`, `fs/{file-max,nr_open}` y `net/ipv4/ping_group_range` (0644, `"low high\\n"` en `0..=0x7fffffff`, `low > high` permitido para deshabilitar); backends opcionales para UTS y rango ping con fallback estático en host tests. | `SysNode`, `SysFile`, `parse_ping_group_range`, `SYSCTL_INO_BASE`. |
| `devfs/mod.rs` | 216 | Punto de entrada de devtmpfs: documentación, constantes, `DeviceMeta` atómico, callbacks de consola, `DevFs`/`FileSystem` y re-exports de los submódulos. | `DevFs`, `set_console_io`, `ConsoleWrite`, `ConsoleRead`, `reset_symlinks`; re-exporta la API de `nodes.rs` y `block.rs`. |
| `devfs/nodes.rs` | 689 | Árbol fijo de once nodos de carácter y directorios estáticos (`pts`, `shm`), registro dinámico de caracteres, `lookup`/`readdir`, mutaciones de directorio (`symlink`/`unlink`/`rmdir`) y validación de colisiones. | `register_char_device`, `unregister_char_device`, `char_device`, `char_device_names`, `reset_char_devices`, `fixed_device_numbers`, `char_device_numbers`, `register_tpm_device`, `unregister_tpm_device`; nodos `null`, `zero`, `full`, `random`, `urandom`, `console`, `tty`, `tty0`, `ttyS0`, `tty1`, `ptmx`, `pts/`, `shm`, `tpm0`, `S_IFCHR`, `S_IFDIR` y `S_IFLNK`. |
| `devfs/block.rs` | 266 | Registro global de dispositivos de bloque, inodos `BlockInode` con E/S por sectores y números sintéticos para procfs/sysfs. | `register_block_device`, `unregister_block_device`, `block_device`, `block_device_names`, `block_device_numbers`, `block_device_size`, `reset_block_devices`; `S_IFBLK \| 0o660`. |
| `devfs/links.rs` | 227 | Tabla global de symlinks dinámicos: `SymlinkInode` (`S_IFLNK \| 0o777`, `size()` = target, `read` del payload), validación de target, colisiones con los otros registros, poda de directorios desaparecidos y reset. | `reset_symlinks`; helpers internos usados por `nodes.rs` y `block.rs` (`symlink`/`read`/`unlink`/`rmdir` llegan por el trait `Inode`). |
| `devfs/tests.rs` + `devfs/tests/symlink.rs` + inline de `devfs/nodes.rs` | 687 + 373 | Tests de host: helpers y 19 tests base de devtmpfs (incluido `tty0`); `symlink.rs` añade 7 tests de symlinks (creación, payload/metadatos, follow/nofollow y cadenas en el VFS, colisiones en ambos sentidos, validación de nombres/targets, poda en directorios dinámicos, `unlink`/`rmdir` y reset) y `nodes.rs` aporta el test de `tpm0`. | 27 tests. |
| `cgroup2/mod.rs` | 60 | Punto de entrada del módulo: declara los submódulos internos y re-exporta la API pública (incluidos eventos, CPU, handles y `PidCgroupHook`). | `Cgroup2Fs`, `Cgroup2Mount`, `CgroupHandle`, `CgroupEvent`, `CgroupEventKind`, `CgroupEventHook`, `set_event_hook`, `clear_event_hook`, `CpuTimes`, `CpuStatHook`, `set_cpu_stat_hook`, `clear_cpu_stat_hook`, `set_process_hooks`, `clear_process_hooks`, `set_pid_cgroup_hook`, `clear_pid_cgroup_hook`, `CurrentPid`, `PidExists`, `PidCgroupHook`, `CONTROLLERS`. |
| `cgroup2/attr.rs` | ~535 | Inventario de atributos v2 (`cgroup.*`, `memory.*`, `pids.*`, `cpu.*`): nombres, inodos sintéticos, payloads, lectura de límites y validación de escrituras; `cgroup.events`/`pids.events`/`cpu.stat` formateados, recoge eventos `Populated`/`Frozen` al escribir y consulta `CpuStatHook`. | `Attr` (privado), `CONTROLLERS`; `content`/`write` usados por los inodos. |
| `cgroup2/hooks.rs` | 175 | Callbacks globales: PID actual/existencia, migración de PID a ruta (`PidCgroupHook`), hook de eventos (`Populated`/`Frozen`/`Removed`, se llama fuera del lock), hook de CPU (`CpuTimes`) y `PendingEvent`/`emit_events` en orden. | `CurrentPid`, `PidExists`, `PidCgroupHook`, `CgroupEvent`, `CgroupEventKind`, `CgroupEventHook`, `set_event_hook`, `clear_event_hook`, `CpuTimes`, `CpuStatHook`, `set_cpu_stat_hook`, `clear_cpu_stat_hook`, `set_process_hooks`, `clear_process_hooks`, `set_pid_cgroup_hook`, `clear_pid_cgroup_hook`. |
| `cgroup2/inode.rs` | ~560 | Inodos del VFS de la jerarquía: directorios, atributos, `mkdir`/`rmdir` (emite `Removed` antes de soltar el nodo y `Populated` del padre después), `readdir`, metadatos owner/modo, `cgroup.procs`/`threads` vivos, montaje, `Cgroup2Mount` y `CgroupHandle` (`add_cpu_usage`/`add_cpu_time`, saturantes, `NotFound` tras `rmdir`). | `Cgroup2Fs`, `Cgroup2Mount`, `CgroupHandle`; `FileSystem`/`Inode` implementados. |
| `cgroup2/state.rs` | ~480 | Árbol en memoria y estado por nodo: `subtree_control`, freezer, `NodeMeta` (uid/gid/modo), límites `memory.*`/`pids.*`/`cpu.*`, PIDs e hilos deduplicados con migración y filtro de vivos, `populated`, `CpuTimes` saturantes, `parse_cpu_max`/`parse_cpu_weight` y `format_cpu_stat`. | `State`, `Inner`, `DirNode`, `NodeMeta`, `Limits`, `Cpu`, `CpuTimes`, `UNLIMITED`. |
| `cgroup2/tests.rs` + `cgroup2/tests/` | ~2.2k | Tests de host: helpers y módulos `attributes`, `memory`, `pids`, `tree`, `events` (transiciones/hook/rmdir), `cpu` (`cpu.*`, handles y hook), delegación de owner/modo, migración y filtrado de vivos. | 26 tests. |
| `ext4.rs` | 509 | Estructuras on-disk de ext4, validación de geometría y sonda de montaje. | `Ext4Superblock`, `Ext4Inode`, `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`, `probe`, `mount_ro`, `Ext4`. |
| `ext4_fs.rs` | 171 | Fachada del adaptador VFS sobre `libs/ext4-ro`: monta el parser, expone `Ext4Fs` (`FileSystem`, `statfs`), `root`/`fs_id`/`is_writable` y crea el `MountContext` (estado, inodos, directorios, `fs_id` y `writable`). | `Ext4Device` (re-export), `Ext4Fs`, `Ext4Fs::new`, `root`; `FileSystem` implementado. |
| `ext4_fs/device.rs` | 132 | `Ext4Device`: adaptador a `ext4_ro::BlockDevice`/`WritableBlockDevice` con una caché de bloques por montaje; las escrituras pequeñas se bufferizan en la caché y `barrier` vuelca las entradas sucias coalescidas y llama `flush`; las grandes van directas y actualizan las entradas cacheadas. | `Ext4Device::new`, `Ext4Device::with_cache` (solo tests). |
| `ext4_fs/block_cache/mod.rs` | 580 | Caché LRU de 512 bloques de 4 KiB (2 MiB), read-ahead de 8 bloques (32 KiB) con fallback a un bloque, entradas sucias con volcado por rangos contiguos (`flush_dirty`), actualización en sitio (`update_range`), contadores y expulsión que vuelca sucias. `Ext4Device` salta la caché para lecturas/escrituras >= 64 KiB. | `BlockCache`, `BlockCacheStats`, `CACHE_BLOCK_SIZE`, `DEFAULT_CACHE_ENTRIES`, `DEFAULT_PREFETCH_BLOCKS` (privados del módulo). |
| `ext4_fs/block_cache/tests.rs` | 238 | 7 tests: aciertos/read-ahead, sub-bloques, fallback al final, LRU, invalidación exacta, troceo de rangos y escritura diferida/expulsión sucia. | — |
| `ext4_fs/inode.rs` | 496 | `MountContext` compartido (estado, inodos, directorios, `fs_id` y `writable`) y `Ext4Inode`: implementa `Inode` sobre el parser usando las APIs por inodo de `ext4-ro` (`*_at`, `readlink_ino`, `for_each_entry_in`), `lookup` consulta la `DirCache` perezosa y resuelve solo el componente pedido, `readdir_cached` cachea el listado con streaming y lo instala bajo el lock del filesystem, `read` usa la instantánea del `InodeSlot`, `write`/`truncate` actualizan el slot y notifican el page cache, y `set_mode`/`set_owner`/`set_times`/`mknod`/xattrs persisten con `ext4-ro` actualizando el slot. | `Ext4Inode`, `MountContext` (privados); `Inode` implementado. |
| `ext4_fs/inode_cache.rs` | 207 | Tabla por montaje de slots de inodo compartidos por handles vivos y entradas de `DirCache`: la tabla guarda `Weak<InodeSlot>`, los slots los poseen los handles y la caché de directorios, y `release` retira la entrada débil cuando se suelta el último handle; `InodeSlot::ino()` expone el número on-disk; tests (3). | `InodeCache`, `InodeSlot`, `new_cache`, `acquire`, `store`, `release`, `InodeSlot::ino` (privados del módulo). |
| `ext4_fs/dir_cache.rs` | 482 | Caché de entradas de directorio por montaje, acotada a 16384 entradas con expulsión LRU por directorio: entradas `Ready`/`Pending`, snapshot `Arc<Vec<DirEntry>>` del listado (`listing`/`store_listing`), listados completos o parciales, distingue `DirLookup::Hit`/`Pending`/`Absent`, resolución perezosa al consultar, invalidación total del snapshot en mutaciones y no cachea directorios mayores que el presupuesto; tests (5). | `DirCache`, `DirLookup`, `DirSlot`, `DEFAULT_DIR_CACHE_ENTRIES` (privados del módulo). |
| `ext4_fs/meta.rs` | 99 | Helpers puros para persistir metadatos: merge de modo conservando el tipo, conversion de `Timespec` a segundos ext4, conversion `dev_t` Linux <-> campo ext4 y mapeo de errores xattr (`ENODATA`/`EOPNOTSUPP`). Tests unitarios (3). | `merge_mode`, `timespec_seconds`, `ext4_device_field`, `map_xattr_error`, `map_xattr_write_error` (privados del módulo). |
| `ext4_fs/error.rs` | 56 | Traducción de `ext4_ro::Error`, `WriteError` y errores de bloque a `KernelError`. | `map_error`, `map_write_error`, `map_device_error` (privados del módulo). |
| `ext4_fs/tests.rs` | 960 | Tests host del adaptador: dispositivo y caché, modos de montaje, mapeo de errores, metadatos persistentes, xattrs (incluido `security.capability`), `mknod`, `nlink`, `blocks`, `statfs`/`sync`, `shared_writable`, lecturas cacheadas y persistencia con `e2fsck -fn` sobre una imagen real. | 22 tests. |
| `vfat/mod.rs` | 650 | `VFatFs`/`VFatState`: parseo de BPB FAT12/16/32, lectura/escritura de sectores, FAT espejo, cadenas de clusters, reserva/liberacion, FSInfo y `FileSystem` (`statfs`, `sync`). | `VFatFs`. |
| `vfat/dir.rs` | 660 | Directorios FAT: parser de entradas + LFN, huecos libres, crecimiento por clusters, creacion/borrado/rename, `..` y metadatos de entrada. | Internos del modulo. |
| `vfat/name.rs` | 320 | Nombres 8.3, LFN UTF-16LE, checksum, atributos y conversion de timestamps DOS/Unix. | Internos del modulo. |
| `vfat/inode.rs` | 980 | Implementacion de `Inode` sobre FAT: lookup/readdir/read/write/truncate/create/mkdir/unlink/rmdir/rename, metadatos y `statfs`/`sync`. | `VFatInode`. |
| `vfat/tests.rs` | 380 | Tests host con `mkfs.vfat`: FAT12/16/32, LFN, subdirectorios, rename, huecos, lectura de arboles mtools y `fsck.vfat -n`. | 6 tests. |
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
| `sysfs/` | ~4200 | `mod.rs` (montaje y re-exports), `catalog.rs` (clases e inventario vivo de block, tty del replay, `tpm0`/DRM y llamada a los hooks de net/input), `input.rs` (modelo `InputDeviceInfo`/`InputAbsInfo`, hook `InputDevicesHook`, fallback `event0`/`event1`), `net.rs` (modelo `NetDeviceInfo`, hook `NetDevicesHook`, fallback `lo`/`eth0`), `attr.rs` (`dev`/`uevent`/`subsystem`, atributos net completos, `tpm_version_major`, input `name`/`phys`/`uniq`/`properties`, `capabilities/{ev,key,rel,abs,msc,sw,led,snd}`, `id/*` y atributos del padre virtio de DRM), `node.rs` (árbol, inodos con stride 16 en net, symlinks de clase y `/sys/dev`, `bus/virtio`), `uevent.rs` (validación de `uevent` y hook `set_uevent_hook`), `input_tests.rs`/`net_tests.rs`, `replay_tests.rs` y `tpm_tests.rs`. | `SysFs`, `Uevent`, `UeventAction`, `UeventHook`, `set_uevent_hook`, `clear_uevent_hook`, `InputDeviceInfo`, `InputAbsInfo`, `InputDevicesHook`, `set_input_devices_hook`, `clear_input_devices_hook`, `NetDeviceInfo`, `NetDevicesHook`, `set_net_devices_hook`, `clear_net_devices_hook`; publica tty, block, net/input dinámicos, tpm y drm con `/sys/class/...` y `/sys/dev/...` como symlinks, atributos, padre virtio sintético (`device/`) para libdrm y `uevent` escribible. |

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
   `ext4_fs/meta.rs` concentra helpers de metadatos/dev/xattr y
   `ext4_fs/error.rs` el mapeo de errores; `vfat/` es el ejemplo de filesystem
   on-disk nuevo con subdirectorios y `Inode` propio.

### Cambios en VFS, permisos y montajes

1. El VFS está partido por responsabilidad: `vfs/node.rs` (traits/tipos),
   `vfs/file.rs` (`InodeFile`/`FileSystem`/`Mount`), `vfs/permissions.rs` (DAC),
   `vfs/walk.rs` (path walk), `vfs/registry.rs` (`Vfs`) y `vfs/mod.rs` (solo
   declaraciones/re-exports).
2. Los permisos viven en `permissions.rs`: amplía `Credentials`/`InodeMeta` o
   añade un `check_*` con test inline; las variantes `*_as` de `Vfs` y el walker
   deben usar el mismo helper. Los tests de DAC están en `vfs/permissions.rs` y
   `vfs/tests/permissions.rs`.
3. La tabla de montajes vive en `mount/namespace.rs`; `mount/attrs.rs` traduce
   `MOUNT_ATTR_*` y `mount/tree.rs` implementa árboles detached. `Vfs` solo
   delega y añade las variantes por credenciales. Al añadir una operación de
   montaje, impleméntala en `MountNamespace` y exponla en `Vfs`.
4. No hay dentry cache en el VFS; ext4 tiene una caché de directorios por
   montaje (`ext4_fs/dir_cache.rs`, LRU acotada a 16384 entradas) que `lookup`
   consulta y rellena y las mutaciones invalidan. `dirfd`/`flock`/locks POSIX
   siguen en `kernel`.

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

1. Añade el método al trait correspondiente en `vfs/node.rs` o `vfs/file.rs` (`Inode`, `File`,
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
   de solo lectura devuelven `EROFS`. No hay controladores reales: `memory.*`
   son constantes de laboratorio y los límites no se aplican; `cpu.stat` usa
   contadores `CgroupHandle` o `CpuStatHook` (sin lock), `cpu.max`/`cpu.weight`
   validan rango y se guardan sin aplicar.
4. Los PIDs de `cgroup.procs` y los TIDs de `cgroup.threads` se guardan en
   listas deduplicadas por nodo y migran entre nodos; `pids.current`,
   `cgroup.procs` y `populated` filtran los PIDs que `pid_exists` da por
   muertos (el kernel excluye zombis). `NodeMeta` guarda uid/gid/modo de
   directorios y atributos (los atributos heredan el dueño del directorio hasta
   un `chown` explícito). `set_pid_cgroup_hook(pid, path)` informa de cada
   migración para `/proc/<pid>/cgroup`. Los cambios de `populated`/`frozen` y el
   `rmdir` se emiten por `set_event_hook` fuera del lock (`CgroupEvent { path,
   ino, kind }`, orden `Removed` antes de soltar el nodo y `Populated` del
   padre después); la raíz conserva el valor histórico 2 sin emitir eventos de
   población.

### Cambios en sysfs

1. El árbol se define en `node.rs` (`Node`, `lookup`, `readdir`, inodos y
   symlinks); los atributos y su contenido en `attr.rs`; el inventario de
   clases y el snapshot vivo de block en `catalog.rs`; la validación de
   `uevent` y el hook en `uevent.rs`.
2. Los dispositivos se publican en `/sys/devices/virtual/<class>/<device>` y
   `/sys/class/<class>/<device>` es un symlink relativo a esa ruta canónica.
   Mantén ambos rangos de inodos separados (dispositivos y symlinks de clase) y
   actualiza `inodes_are_unique_and_stable_across_both_views`. Los nodos DRM
   añaden `device/` (padre virtio-pci con `subsystem` relativo
   `../../../../../bus/virtio`, `uevent` con `PCI_SLOT_NAME` y `vendor`/
   `device`/`revision`/`subsystem_vendor`/`subsystem_device`) y
   `/sys/bus/virtio` usa los inodos 22/23; el rango del padre DRM empieza en
   1280.
3. Solo `Attribute::Uevent` admite `write`/`truncate`; el resto de atributos y
   operaciones de namespace devuelven `EROFS`. Un test de escritura de `uevent`
   debe tomar `sysfs::uevent::TEST_LOCK` para no interferir con el hook global.
   Los hooks de input/net usan almacenamiento thread-local bajo `cfg(test)` para
   aislar tests en paralelo; en producción son `SpinLock` globales.
   `replay_tests.rs` fija el contrato con `kernel/src/net/uevent.rs`: cada nodo
   tty del replay debe existir en `/sys/devices/virtual/tty/<name>` y su
   symlink de clase debe resolver al mismo inodo. La clase `net` publica `lo`
   (ifindex 1, tipo 772) y `eth0` (ifindex 2, tipo 1) con `ifindex`/`type`/
   `address` y `uevent` `INTERFACE=<nombre>\nIFINDEX=<n>\n`; el snapshot
   `NETLINK_KOBJECT_UEVENT` incluye ambos con `INTERFACE` e `IFINDEX`.
4. Para conectar la re-emisión al netlink del kernel, registra el hook con
   `set_uevent_hook` desde `kernel/src/net/uevent.rs`; kernel-fs no depende de
   `kernel-net`.

### Nuevo nodo especial

- **devtmpfs (carácter)**: añade la entrada a la tabla `NODES` de
  `devfs/nodes.rs`; si el comportamiento es nuevo, amplía `DevKind` y los
  `match` de `read`/`write`. Los nodos de consola incluyen `tty0` como alias
  (`major` 4, `minor` 0) desde `fixed_device_numbers`.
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
se consumen en `kernel/src/vfs/`.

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
| `vfs` | 45 | Resolución, symlinks y chroot, montaje anidado, solo lectura, sobremontaje, bind de directorio/fichero y recursivo, `MS_REMOUNT`/`MS_MOVE`, umount normal y detach, identidad de caché y snapshots; walk con permisos y DAC (root/capabilities/sticky), `*_as`, namespaces clonados, atributos recursivos, árboles detached y opciones tmpfs en `mount_api`. |
| `mount` | 19 | Flags y máscara mutable, cobertura de prefijos, IDs únicos, montajes anidados, bind/move y `path_covers`; `MOUNT_ATTR_*`/`MountAttrUpdate`/atime y rechazos. |
| `block` | 8 | CRC32, lectura por sectores/bloques, `PartitionDevice`, escritura y límites. |
| `partition` | 13 | MBR/GPT válidos, protective MBR, CRC, capacidad y errores. |
| `tmpfs` | 32 | Crear, leer, escribir, sparse, truncate, readdir, errores, `cache_id`, `shared_writable`/`cache_sharable`, `mknod` de ficheros/FIFOs y xattrs; opciones `mode=`/`size=` (octal, K/M/G binario, duplicados, inválidos), aplicación a la raíz, contabilidad de bytes vivos, `ENOSPC`, `EFBIG` antes del cargo, shrink/unlink/hard links, `with_mount_data` y timestamps con avance de reloj; el contrato de symlink/hard link/rename se cubre desde el VFS del kernel. |
| `cpio_fs` | 8 | Índice por prefijo, inos deterministas, `cache_id` y `EROFS`. |
| `procfs` | 24 | Backend dinámico, `self`, readlink, fallback, offsets, `EROFS`, VFS `ro`, `fdinfo`, `/proc/<pid>/ns/{mnt,uts}`, status con capabilities, nodos de login (`loginuid`, `uid_map`, `limits`), `proc_sys` (hostname/domainname y `net/ipv4/ping_group_range`) y seguimiento VFS de `/proc/self/exe`. |
| `devfs` | 27 | Árbol de once nodos (incluido `tty0`), modos, null/zero/full, random, consola, `ENXIO`, mutaciones, registro de bloque y de carácter anidado, lectura por sectores, `EROFS`, validación de nombres y metadata mutable (`set_mode`/`set_owner`) en nodos fijos, dinámicos, bloque y directorios; 7 tests de symlinks (creación, payload, follow/nofollow y cadenas en el VFS, duplicados y colisiones, nombres/targets inválidos, poda en directorios dinámicos, `unlink`/`rmdir` y reset) y el test de `tpm0`. |
| `devpts` | 4 | Montaje por VFS, `ptmx`/esclavos, deferencia a la capa PTY, metadata mutable de esclavos y mutaciones `EROFS`. |
| `char` | 2 | Tokens de mapping (retain/release por página) y validación de nombres. |
| `ext4` | 7 | Magic, geometría, offsets, extents y `mount_ro`. |
| `ext4_fs` | 43 | Adaptador de dispositivo y caché de bloques (7 tests en `block_cache`), inodo cacheado (3 tests en `inode_cache`), caché de directorios (5 tests en `dir_cache`), helpers de metadatos persistentes/`dev_t`/errores xattr (3 tests en `meta`), modos de montaje, mapeo de errores, imagen ext4 sintética con lookup real, metadatos/xattrs/`mknod` persistentes, aislamiento entre montajes, `EROFS`, dispositivo sin cambios, coherencia tras `write`/`truncate` y `e2fsck` sobre imagen real. |
| `btrfs` | 7 | Magic, geometría, offsets y `mount_ro`. |
| `ninep` | 22 | Handshake, `msize`, attach, walk, read/readdir, create/write/truncate, mkdir/mknod/symlink/readlink, hard link/rename, setattr, fsync, clunk en error, `Rlerror`, respuestas malformadas y versión no soportada. |
| `overlay` | 39 | Lower RO, upper RW, whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links, rename de ficheros, rollback, merge, directorios, errores y `RDONLY`. |
| `sysfs` | 39 | Clases tty/block/net/input/tpm/drm, catálogo dinámico de input (`event0..event7`, capacidades y `id/*`) y net (`ifindex`/`iflink`/`flags`/`mtu`/`operstate`/`carrier`/`speed`, etc.), hooks de registro y fallback, symlinks de clase y `/sys/dev/{char,block}`, escritura de `uevent` con validación, `EROFS`, inodos únicos, VFS y replay canónico de todos los tty. |
| `cgroup2` | 26 | Inventario de atributos, límites `memory.*`/`pids.*`/`cpu.*` por nodo, validación `max`/dígitos, `EINVAL`/`EROFS`, PIDs e hilos deduplicados, `populated` recursivo, eventos `Populated`/`Frozen`/`Removed` con hook fuera de lock y orden de `rmdir`, `pids.events` estable, `cpu.stat`/`cpu.max`/`cpu.weight`, `CgroupHandle` y `CpuStatHook`, hooks de proceso y montaje por VFS. |
| **Total** | **370** | |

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
- `ninep/proto.rs` (847) y `overlay.rs` (767) superan el límite blando de 600;
  `ninep/proto.rs` está por encima del duro de 800 y debe dividirse al tocarlo
  (`ninep/proto/{wire,reader,messages}.rs`). Los antiguos `vfs.rs` (1982),
  `mount.rs` (387) y `tmpfs.rs` (1119) se dividieron en `src/vfs/`, `src/mount/` y
  `src/tmpfs/`: sus módulos (`vfs/permissions.rs` 575, `vfs/registry.rs` 488,
  `mount/namespace.rs` 423, `tmpfs/inode.rs` 501) quedan por debajo del blando
  y ningún archivo de producción pasa del duro; el mayor es `vfs/permissions.rs`.
  `devfs` ya está
  dividido en `src/devfs/`: `mod.rs` (216), `nodes.rs` (586), `block.rs` (266),
  `links.rs` (227), `tests.rs` (684) y `tests/symlink.rs` (373); todos quedan
  por debajo del límite duro y solo `tests.rs` supera ligeramente el blando.
  `ninep.rs`
  (126) es solo la fachada y `ninep/inode.rs` (444) queda por debajo del blando;
  `ninep/tests.rs` (1510) es un archivo de tests y sigue el mismo criterio que
  `overlay/tests.rs`. El overlay ya separó `copy.rs`, `links.rs`, `xattr.rs` y
  `tests.rs`; mantén las operaciones nuevas en el módulo correspondiente.
  `ext4_fs.rs` (171) ya está dividido en `ext4_fs/`: `device.rs` (132),
  `block_cache/mod.rs` (580) + `block_cache/tests.rs` (238), `inode.rs` (480),
  `inode_cache.rs` (196), `dir_cache.rs` (408), `meta.rs` (189), `error.rs`
  (56) y `tests.rs` (718); todos quedan por debajo del límite blando salvo
  `tests.rs`. Mantén la caché de bloques en `block_cache/`, la de inodos en
  `inode_cache.rs` y la de directorios en `dir_cache.rs`.
  `cgroup2.rs` (711) se dividió en `src/cgroup2/` (`mod.rs` 47, `attr.rs` 471,
  `hooks.rs` 35, `inode.rs` 354, `state.rs` 186 y tests en `tests.rs` más
  `tests/`); todos los archivos quedan por debajo del límite blando. Mantén
  `mod.rs` limitado a declaraciones y re-exportaciones.

## Archivos añadidos (extensiones de escritorio, 2026-12-19)

- `src/procfs/api.rs`: trait `ProcBackend`, `ProcProcess`, `ProcFdInfo`, tabla
  de backend instalada y funciones `set_backend`/`clear_backend`/`backend`.
- `src/procfs/paths.rs`: resolución y listados de `/proc` (`root_*`,
  `process_lookup/entries`, `task_*`, `net_*`, `ns_*`, `fd*`) y contenido por
  defecto de `/proc/net`.
- `src/procfs/process.rs`: acceso por PID, tablas `COMM_NAMES`, formateo de
  `stat`/`status`/`smaps`, `loginuid`/`limits`, `comm` y utilidades.
- `src/procfs/node_impl.rs` y `src/procfs/unit_tests.rs`: `impl Node` y tests
  inline de fdinfo/login separados para respetar el límite de tamaño.
- `src/procfs/desktop_tests.rs`: tests de task/comm, statm/smaps/environ/auxv/
  io/sched, `/proc/net`, `/proc/stat`, `/proc/cpuinfo`, control de acceso y
  sysctl ampliado.
- `src/sysfs/drm_connectors.rs` y `src/sysfs/vt.rs`: hooks de conectores DRM y
  VT activo (thread-local en tests).
- `src/sysfs/node/inode.rs` y `src/sysfs/node/inventory.rs`: `Inode` de sysfs y
  cálculo de inodos/listados extraídos de `node.rs`.
- `src/sysfs/desktop_tests.rs`: tests de conectores/EDID, VT activo, árbol de
  CPU/firmware/módulos/buses y clases nuevas.
