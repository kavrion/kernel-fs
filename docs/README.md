# kernel-fs — documentación

Esta carpeta reúne la documentación de `kernel-fs`, la capa de ficheros del
kernel: objetos del VFS, resolución de paths, registro de montajes y drivers de
filesystem. El portal no sustituye a los documentos técnicos ni a
`estructura.md`: sirve para decidir qué documento leer, qué módulo tocar y qué
test o smoke valida el cambio. El live y el sistema instalado arrancan ambos con
el kernel Kavrion: el live monta ISO9660 (Rock Ridge/Joliet) + SquashFS
(gzip/LZ4) + loop + overlay con el initramfs propio y systemd-boot UEFI, sin
kernel Arch ni `quiet`.

## Qué es esta carpeta y cómo usarla

`docs/` se organiza en cuatro niveles:

| Nivel | Documento | Rol |
|---|---|---|
| Portal | `README.md` (este archivo) | Navegación, mapa por tareas y estado resumido. |
| Índice | [`tecnica.md`](tecnica.md) | Tabla de dominios y criterio para elegir cada uno. |
| Detalle | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md), [`02-filesystems.md`](tecnica/02-filesystems.md), [`03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) | Diseño del VFS, comportamiento de cada driver, errores y límites. |
| Estructura | [`estructura.md`](estructura.md) | Organización del crate, árbol de `src/` y límites de dependencia. |

Rutas de lectura recomendadas:

| Perfil | Orden |
|---|---|
| Consumir la API desde `kernel` | [`02-interfaz-publica.md`](02-interfaz-publica.md) → `tecnica/01-arquitectura-y-vfs.md` y `tecnica/02-filesystems.md` → `../src/vfs/mod.rs` |
| Añadir un filesystem | `estructura.md` §4 → `tecnica/01-arquitectura-y-vfs.md` §arquitectura/§montajes → tests del módulo |
| Depurar un montaje o un path | `tecnica/01-arquitectura-y-vfs.md` §paths/§montajes → `../src/vfs/`, `../src/mount/`, `../src/path.rs` |
| Revisar límites y deuda | `tecnica/03-errores-tests-limites.md` → `estructura.md` §6-§7 |

Convenciones: documentación en español, identificadores y comentarios de código
en inglés, sin `unsafe` en el crate y sin crates externos.

## Inventario de documentos

| Documento | Propósito | Contenido | Cuándo usarlo | Secciones clave |
|---|---|---|---|---|
| [`../README.md`](../README.md) | Índice del repositorio | Enlaces a las páginas de `docs/` | Primera lectura | Enlaces |
| [`tecnica.md`](tecnica.md) | Índice técnico | Tabla de dominios y regla de lectura | Para elegir el documento de detalle | Documentos, Regla de lectura |
| [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) | Arquitectura y VFS | Arquitectura, módulos, identidad de caché/invalidación, CpioFs, paths y montajes | Para consumir el VFS o depurar paths y montajes | Arquitectura, Identidad de caché, Paths, Montajes |
| [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) | Drivers de filesystem | tmpfs, procfs (incluidos `/proc/<pid>/ns/{mnt,uts}`), devtmpfs (incluido el registro de bloque y `tty0`), devpts, overlay, ext4, vfat, btrfs, 9p RW, cgroup2 (`memory.*`/`pids.*`) y sysfs | Antes de consumir o modificar un driver | tmpfs, procfs, devtmpfs, devpts, overlay, ext4, vfat, 9p, cgroup2, sysfs |
| [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) | Calidad y límites | Errores, suite de host y limitaciones/próximos pasos | Para validar un cambio o revisar deuda | Errores, Tests, Limitaciones |
| [`estructura.md`](estructura.md) | Organización del crate | Árbol de `src/`, responsabilidad por archivo, mapa de módulos, dónde añadir código y límites de dependencia | Antes de añadir un módulo, un nodo especial o un test | §2 Responsabilidad por archivo, §3 Mapa de módulos, §4 Dónde añadir código, §6 Qué no debe entrar, §7 Límites |
| `README.md` | Portal de navegación | Inventario, mapa por tareas, contratos, tests y deuda | Para orientarse rápido sin leer los otros documentos completos | Este documento |

Fuera de `docs/`, las referencias primarias son
[`../src/lib.rs`](../src/lib.rs) (re-exports y límites del crate),
[`../Cargo.toml`](../Cargo.toml) (dependencias) y los módulos de `../src/`.

## Páginas del README raíz

El README raíz es un índice breve. El contenido que alojaba está en:

| Página | Contenido |
|---|---|
| [`01-proposito.md`](01-proposito.md) | Propósito, capa y dependencias del crate. |
| [`02-interfaz-publica.md`](02-interfaz-publica.md) | API pública por módulo: VFS, paths, drivers, bloque y dispositivo. |
| [`03-estado.md`](03-estado.md) | Estado por bloques F3/F4 y límites conocidos. |
| [`04-build-y-testing.md`](04-build-y-testing.md) | Comandos de test y comprobación. |
| [`05-roadmap.md`](05-roadmap.md) | Próximos pasos de filesystems, VFS y devtmpfs. |
| [`06-licencia-y-referencias.md`](06-licencia-y-referencias.md) | Documentación relacionada, licencia y workspace. |

## Mapa orientado a tareas

| Quiero... | Documento y sección | Código | Verificación |
|---|---|---|---|
| Añadir un filesystem nuevo | `estructura.md` §4 «Nuevo filesystem»; [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §arquitectura | `../src/vfs/node.rs`/`file.rs` (`FileSystem`, `Inode`), `../src/lib.rs` | Tests del módulo nuevo; `cargo test -p kernel-fs --offline` |
| Entender cómo se resuelve un path | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §paths | `../src/path.rs`, `../src/vfs/walk.rs`, `../src/vfs/registry.rs` (`resolve`, `resolve_relative`, `mount_snapshot`) | `path::tests`, `vfs::tests` |
| Montar o desmontar un filesystem | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §montajes | `../src/mount.rs`, `../src/mount/namespace.rs`, `../src/vfs/registry.rs` (`mount`, `mount_fs`, `umount`) | `mount::tests`, `vfs::tests` |
| Definir o revisar un namespace o atributo de montaje | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §montajes | `../src/mount/namespace.rs` (`MountNamespace`, `MountNamespaceRegistry`, `unshare_mount_namespace`), `../src/mount/attrs.rs` (`MountAttrUpdate`), `../src/mount/tree.rs` (`DetachedMountTree`, `OpenTree`) | `mount/tests.rs`, `mount/attrs.rs`, `vfs/tests/mount_api.rs` |
| Comprobar permisos POSIX o usar credenciales | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §permisos | `../src/vfs/permissions.rs` (`Credentials`, `AccessMode`, `InodeMeta`, `check_*`), variantes `*_as` en `../src/vfs/registry.rs`/`walk.rs` | `vfs/permissions.rs`, `vfs/tests/permissions.rs` |
| Parsear o aplicar `tmpfs mode=`/`size=` | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §tmpfs | `../src/tmpfs/options.rs`, `../src/tmpfs/mod.rs` (`TmpfsMountOptions`, `with_mount_data`, `apply_mount_options`) | `tmpfs/options.rs`, `tmpfs/tests/{options,size}.rs` |
| Añadir un nodo a `/dev` | `estructura.md` §4 «Nuevo nodo especial»; [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §devtmpfs | `../src/devfs/nodes.rs` (`NODES`, `DevKind`) y `../src/devfs/mod.rs` (`set_console_io`); symlinks en `../src/devfs/links.rs` | `devfs::tests`; `boot-smoke.sh`/`interactive-smoke.py` |
| Registrar un dispositivo de bloque o depurar `/dev/vda1` | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §devtmpfs y [`03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §límites | `../src/devfs/block.rs` (`register_block_device`, `unregister_block_device`, `block_device`, `block_device_names`, `reset_block_devices`); publicación en `kernel/src/virtio_blk.rs` | `devfs::tests`; `partition-smoke.py` |
| Montar o escribir en un share 9P2000.L | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §9p | `../src/ninep.rs`, `../src/ninep/proto.rs` y `../src/ninep/inode.rs` (`NinePFs`, `NinePInode`, `NinePChannel`, `Qid`); transporte en `kernel/src/virtio_9p.rs` | `ninep::tests`; `9p-smoke.py` |
| Exponer un dato nuevo en `/proc` | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §procfs | `../src/procfs.rs` (`ProcBackend`, `ProcProcess`); `kernel/src/proc_backend.rs` | `procfs::tests`; `boot-smoke.sh` |
| Montar un disco ext4 (RO o RW) | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §ext4 | `../src/ext4_fs.rs`, `../src/ext4_fs/{device,block_cache,dir_cache,inode,inode_cache,meta}.rs` (`Ext4Fs`, `Ext4Device`, `Ext4Inode`, `DirCache`); `../src/block.rs` (`write_blocks`); `kernel/src/virtio_blk.rs`, `kernel/src/vfs/`; `ext4-ro` (`readdir_inode`) | `ext4_fs::tests`, `ext4_fs::block_cache::tests`, `ext4_fs::dir_cache::tests`, `ext4_fs::inode_cache::tests`, `ext4-smoke.py`, `ext4-rw-smoke.py`, `partition-smoke.py` |
| Montar o escribir FAT12/16/32 | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §vfat | `../src/vfat/{mod,dir,name,inode}.rs` (`VFatFs`, `VFatInode`) | `vfat::tests`; `fsck.vfat -n`/`mtools` en host |
| Montar devpts sobre la capa PTY | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §devpts | `../src/devpts.rs` (`DevPtsFs`, `reset_slave_metadata`) | `devpts::tests` |
| Parsear una tabla MBR o GPT | `estructura.md` §2; [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §módulos | `../src/partition.rs` (`read_partitions*`) | `partition::tests`; `partition-smoke.py` |
| Leer o escribir una partición como dispositivo | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §ext4; `estructura.md` §2 | `../src/block.rs` (`BlockDevice`, `write_blocks`, `PartitionDevice`) | `block::tests`; `partition-smoke.py`, `ext4-rw-smoke.py` |
| Implementar copy-up, whiteouts, hard links, rename o xattrs de overlay | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §overlay | `../src/overlay.rs`, `../src/overlay/copy.rs`, `../src/overlay/links.rs`, `../src/overlay/xattr.rs`, `../src/overlay/tests.rs` | `overlay::tests`; `overlay-smoke.py` |
| Crear symlinks, hard links, FIFOs, renombrar o cambiar metadatos | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §tmpfs/§devtmpfs y [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §contrato de Inode | `../src/tmpfs/{node,inode}.rs` (`NodeData`, `FileMeta`), `../src/devfs/nodes.rs` y `../src/devfs/links.rs` (symlinks de `/dev`), `../src/overlay.rs`, `../src/overlay/links.rs`, `../src/vfs/node.rs` (`Inode`) | `tmpfs::tests`, `devfs::tests`, `overlay::tests`, `vfs::tests`; `fsmeta-smoke.py`, `mknod-smoke.py` y `overlay-smoke.py` |
| Leer o escribir `memory.*`/`pids.*` de cgroup2 | [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) §cgroup2 | `../src/cgroup2/attr.rs` (`Attr`), `../src/cgroup2/state.rs` (`Limits`), `../src/cgroup2/inode.rs` (`Cgroup2Fs`) | `cgroup2::tests`; `boot-smoke.sh` |
| Añadir o depurar xattrs | [`tecnica/02-filesystems.md#xattrs`](tecnica/02-filesystems.md#xattrs) | `../src/vfs/node.rs` (`get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr`), `../src/tmpfs/inode.rs`, `../src/overlay/xattr.rs` | `tmpfs::tests`, `overlay::tests`; `xattrflock-smoke.py` y `overlay-smoke.py` |
| Servir el initramfs en `/usr`, `/lib` y `/lib64` | [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) §CpioFs | `../src/cpio_fs.rs`; `kernel/src/vfs/` (`setup_cpio`) | `cpio_fs::tests`; `filemap-smoke.py` |
| Cambiar los flags de un montaje | `estructura.md` §4 «Nuevo flag de montaje» | `../src/mount.rs`; `kernel/src/vfs/` (traducción de `MS_*`) | `mount::tests`, `vfs::tests` |
| Saber qué error devuelve una operación | [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §errores | `../src/vfs/`, `../src/mount/`, driver concreto | Tests del módulo; casos `EROFS`, `ENOTDIR`, `EISDIR`, `ENOENT` |
| Añadir tests de host | `estructura.md` §4 «Nuevos tests» | `#[cfg(test)] mod tests` del módulo afectado | `cargo test -p kernel-fs --offline` |
| Revisar límites de dependencia | `estructura.md` §6-§7 | `../Cargo.toml`, `../src/lib.rs` | `cargo check -p kernel-fs --offline` |

## Mapa de módulos

| Módulo | Archivo | Responsabilidad | API pública principal | Tests host |
|---|---|---|---|---:|
| `vfs` | [`vfs/mod.rs`](../src/vfs/mod.rs), [`vfs/node.rs`](../src/vfs/node.rs), [`vfs/file.rs`](../src/vfs/file.rs), [`vfs/permissions.rs`](../src/vfs/permissions.rs), [`vfs/walk.rs`](../src/vfs/walk.rs), [`vfs/registry.rs`](../src/vfs/registry.rs) | Traits del VFS, `InodeFile`, registro de montajes (`Vfs` sobre `MountNamespace`), identidad de caché, `cache_sharable`/`shared_writable`, hook de modificación, getters de metadatos, operaciones de nodo/enlace/metadata y xattrs con defaults; permisos POSIX DAC con `Credentials`/`AccessMode`/`InodeMeta` (root, capabilities, sticky) y variantes `*_as` de `Vfs`/`walk_mount`; tests en `vfs/tests.rs` y `vfs/tests/{walk,permissions,mount_api}.rs` | `Inode`, `File`, `FileSystem`, `Mount`, `Vfs`, `InodeFile`, `DirEntry`, `StatFs`, `CacheId`, `next_fs_id`, `set_modify_hook`, `Credentials`, `AccessMode`, `InodeMeta`, `check_access`/`check_open`/`check_create`/`check_delete`/`check_rename`/`check_sticky_delete` | 45 |
| `path` | [`path.rs`](../src/path.rs) | Normalización léxica, join contra `cwd`, split padre/hijo y validación de nombres | `normalize`, `resolve_at`, `split_parent`, `validate_name`, `MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH` | 5 |
| `mount` | [`mount.rs`](../src/mount.rs), [`mount/attrs.rs`](../src/mount/attrs.rs), [`mount/namespace.rs`](../src/mount/namespace.rs), [`mount/tree.rs`](../src/mount/tree.rs) | Flags internos de montaje, `MountPoint` con inodo raíz, `MountNamespace` clonable (`unshare`, registro inicial, propagación validada no-op), atención `MOUNT_ATTR_*` (`MountAttrUpdate`, `flags_from_mount_attrs`), `DetachedMountTree`/`OpenTree` y tests (`mount/tests.rs` + `attrs.rs`) | `MountFlags`, `MountPoint`, `MountNamespace`, `MountNamespaceRegistry`, `MountPropagation`, `initial_namespace`, `install_initial_namespace`, `set_initial_namespace`, `unshare_mount_namespace`, `MountAttrUpdate`, `apply_mount_attr_update`, `flags_from_mount_attrs`, `validate_mount_attrs`, `DetachedMountTree`, `OpenTree` | 19 |
| `block` | [`block.rs`](../src/block.rs) | Contrato de dispositivo de bloques síncrono con escritura opcional; vista de partición | `BlockDevice`, `BLOCK_SIZE`, `SECTOR_SIZE`, `PartitionDevice` | 8 |
| `partition` | [`partition.rs`](../src/partition.rs) | Parser de tabla primaria MBR/GPT con CRC32 y protective MBR | `read_partitions`, `read_partitions_with_capacity`, `Partition`, `PartitionKind` | 13 |
| `tmpfs` | [`tmpfs/mod.rs`](../src/tmpfs/mod.rs), [`tmpfs/node.rs`](../src/tmpfs/node.rs), [`tmpfs/inode.rs`](../src/tmpfs/inode.rs), [`tmpfs/options.rs`](../src/tmpfs/options.rs) | Filesystem en RAM con directorios, ficheros, symlinks, FIFOs, hard links, metadatos mutables, xattrs `user.*`, sparse writes, truncado, rename vía take/put, `shared_writable` y opciones `mode=`/`size=` (modo octal; tamaño con K/M/G binario; contabilidad de bytes vivos de ficheros regulares con `ENOSPC`, `EFBIG` antes del cargo; tests en `tmpfs/tests.rs` y `tests/{options,size}.rs`) | `Tmpfs`, `TmpfsMountOptions`, `parse_mount_options`, `parse_octal_mode`, `parse_size`, `TMPFS_DEFAULT_ROOT_MODE`, `TMPFS_BLOCK_SIZE`, `TMPFS_MAX_FILE_SIZE`, `TMPFS_XATTR_BUDGET` | 38 |
| `cpio_fs` | [`cpio_fs.rs`](../src/cpio_fs.rs) | Vista read-only del initramfs indexada por prefijo; `cache_sharable` | `CpioFs`, `CpioEntrySpec` | 8 |
| `procfs` | [`procfs.rs`](../src/procfs.rs) | procfs con backend dinámico y fallback estático; control files `oom_score_adj`/`loginuid`/`uid_map`/`limits`/`proc_sys` (con `/proc/version` = `VERSION_LINE`, `ostype`/`osrelease`/`version` desde `kernel_abi::identity` y `net/ipv4/ping_group_range`); status con `CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb`; `/proc/<pid>/ns/{mnt,uts}` visibles en `lookup`/`readdir` (los enlaces mágicos `mnt:[id]`/`uts:[id]` los resuelve `kernel` en la resolución de paths y `access`) y `/proc/<pid>/exe` seguible por el VFS | `ProcFs`, `ProcBackend`, `ProcProcess`, `set_backend`, `clear_backend` | 24 |
| `devfs` | [`devfs/mod.rs`](../src/devfs/mod.rs), [`devfs/nodes.rs`](../src/devfs/nodes.rs), [`devfs/block.rs`](../src/devfs/block.rs), [`devfs/links.rs`](../src/devfs/links.rs) | devtmpfs con nodos de carácter fijos (once, con `tty0` como alias de consola `4:0`) y dinámicos, metadata mutable (`set_mode`/`set_owner`), callbacks de consola, registro global de bloque y symlinks dinámicos (`/dev/log`) con colisiones coherentes, follow/nofollow en el VFS y `unlink` | `DevFs`, `set_console_io`, `ConsoleWrite`, `ConsoleRead`, `register_block_device`, `unregister_block_device`, `block_device`, `block_device_names`, `reset_block_devices`, `register_char_device`, `unregister_char_device`, `register_tpm_device`, `unregister_tpm_device`, `reset_char_devices`, `reset_symlinks` | 27 |
| `char` | [`char.rs`](../src/char.rs) | Contrato de dispositivo de carácter, registro de mappings y tokens de página | `CharDevice`, `DeviceMapping`, `CharDirEntry` | 2 |
| `devpts` | [`devpts.rs`](../src/devpts.rs) | Vista de `devpts` (`/dev/pts`, `ptmx` 5:2 y esclavos 136:N) sobre la capa PTY del kernel; metadata mutable de esclavos y mutaciones EROFS | `DevPtsFs`, `reset_slave_metadata` | 4 |
| `ext4` | [`ext4.rs`](../src/ext4.rs) | Estructuras on-disk de ext4, validación de geometría y sonda | `Ext4Superblock`, `Ext4Inode`, `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`, `probe`, `mount_ro`, `Ext4` | 7 |
| `ext4_fs` | [`ext4_fs.rs`](../src/ext4_fs.rs), [`ext4_fs/device.rs`](../src/ext4_fs/device.rs), [`ext4_fs/block_cache/mod.rs`](../src/ext4_fs/block_cache/mod.rs), [`ext4_fs/dir_cache.rs`](../src/ext4_fs/dir_cache.rs), [`ext4_fs/inode.rs`](../src/ext4_fs/inode.rs), [`ext4_fs/inode_cache.rs`](../src/ext4_fs/inode_cache.rs), [`ext4_fs/meta.rs`](../src/ext4_fs/meta.rs), [`ext4_fs/error.rs`](../src/ext4_fs/error.rs) | Adaptador VFS sobre `libs/ext4-ro`: lectura, escritura RW cuando el bloque la soporta, namespace, `statfs` dinámico, caché de bloques LRU de 4 KiB por montaje (2 MiB, read-ahead, bypass de lecturas/escrituras grandes, escritura diferida con volcado coalescido en `barrier`), caché de inodos por handles vivos con `Weak<InodeSlot>` y `size` atómico, caché de directorios perezosa (LRU acotada a 16384 entradas, `Ready`/`Pending`/parciales, invalidada en `rename`), `MountContext` compartido y metadatos persistentes (`set_mode`/`set_owner`/`set_times` con `nlink`/`blocks`/`rdev`), `mknod`, xattrs persistentes (ibody/bloque externo, `security.capability`) y `sync`/`statfs` reales | `Ext4Fs`, `Ext4Device`, `Ext4Inode` (privado) | 46 |
| `vfat` | [`vfat/mod.rs`](../src/vfat/mod.rs), [`vfat/dir.rs`](../src/vfat/dir.rs), [`vfat/name.rs`](../src/vfat/name.rs), [`vfat/inode.rs`](../src/vfat/inode.rs) | FAT12/FAT16/FAT32 read-write: BPB, LFN UTF-16LE, nombres 8.3, subdirectorios, create/unlink/rmdir/rename, clusters/FAT espejo, FSInfo, flush y `statfs`; sin xattrs, symlinks ni nodos especiales; `set_owner` en memoria del handle y `set_mode` refleja `READ_ONLY`; montable con `mount -t vfat`/`msdos`/`fat` | `VFatFs`, `VFatInode` | 6 |
| `btrfs` | [`btrfs.rs`](../src/btrfs.rs) | Superbloque btrfs, validación y sonda | `BtrfsSuperblock`, `probe`, `mount_ro`, `Btrfs` | 7 |
| `ninep` | [`ninep.rs`](../src/ninep.rs), [`ninep/proto.rs`](../src/ninep/proto.rs), [`ninep/inode.rs`](../src/ninep/inode.rs) | Cliente 9P2000.L read-write sobre `NinePChannel`: negociación, fids temporales, walk, read/readdir, getattr, clunk, create/mkdir/mknod/symlink/link/rename/unlink, write/truncate, setattr y mapeo de errores | `NinePFs`, `NinePInode`, `NinePChannel`, `Qid`, `MAX_MSIZE` | 22 |
| `overlay` | [`overlay.rs`](../src/overlay.rs), [`overlay/copy.rs`](../src/overlay/copy.rs), [`overlay/links.rs`](../src/overlay/links.rs), [`overlay/xattr.rs`](../src/overlay/xattr.rs) | Overlay read/write sobre lower RO y upper RW con whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links y rename de ficheros | `OverlayFs`, `OverlayConfig`, `WHITEOUT_PREFIX`, `LOWER_INO_FLAG` | 39 |
| `sysfs` | [`sysfs/mod.rs`](../src/sysfs/mod.rs), [`sysfs/catalog.rs`](../src/sysfs/catalog.rs), [`sysfs/input.rs`](../src/sysfs/input.rs), [`sysfs/net.rs`](../src/sysfs/net.rs), [`sysfs/attr.rs`](../src/sysfs/attr.rs), [`sysfs/node.rs`](../src/sysfs/node.rs), [`sysfs/uevent.rs`](../src/sysfs/uevent.rs), [`sysfs/replay_tests.rs`](../src/sysfs/replay_tests.rs), [`sysfs/tpm_tests.rs`](../src/sysfs/tpm_tests.rs) | sysfs sintético con clases tty/block/net/input/tpm/drm como symlinks a `/sys/devices/virtual/...`, `net` desde `NetDevicesHook` (`ifindex`/`iflink`/`type`/`addr_len`/`addr_assign_type`/`dev_id`/`flags`/`mtu`/`address`/`operstate`/`carrier`/`speed` y `INTERFACE`/`IFINDEX`), `input` desde `InputDevicesHook` (`event0..event7` con `dev`/`uevent`/`name`/`phys`/`uniq`/`properties`, `id/*` y `capabilities/{ev,key,rel,abs,msc,sw,led,snd}`), los cinco tty del replay, `tpm0` (`10:224`, `tpm_version_major=2`), `card0`/`renderD128` con padre virtio `device/`, `/sys/dev/{char,block}/MAJ:MIN` y `uevent` escribible con hook | `SysFs`, `Uevent`, `UeventAction`, `UeventHook`, `set_uevent_hook`, `clear_uevent_hook`, `InputDeviceInfo`, `InputAbsInfo`, `InputDevicesHook`, `set_input_devices_hook`, `clear_input_devices_hook`, `NetDeviceInfo`, `NetDevicesHook`, `set_net_devices_hook`, `clear_net_devices_hook` | 39 |
| `cgroup2` | [`cgroup2/mod.rs`](../src/cgroup2/mod.rs), [`cgroup2/attr.rs`](../src/cgroup2/attr.rs), [`cgroup2/hooks.rs`](../src/cgroup2/hooks.rs), [`cgroup2/inode.rs`](../src/cgroup2/inode.rs), [`cgroup2/state.rs`](../src/cgroup2/state.rs) | cgroup v2 en memoria: atributos core, `memory.*`/`pids.*`/`cpu.*`, límites por nodo, PIDs/hilos deduplicados, `cgroup.events` (`populated`/`frozen`/`Removed`) con hook sin locks, `cpu.stat` con `CpuTimes` + hook, `Cgroup2Mount`/`CgroupHandle` con `add_cpu_usage`/`add_cpu_time`, `pids.events` estable, hooks de proceso y tests `tests/{attributes,memory,pids,tree,events,cpu}.rs` | `Cgroup2Fs`, `Cgroup2Mount`, `CgroupHandle`, `CgroupEvent`, `CgroupEventKind`, `CgroupEventHook`, `set_event_hook`, `clear_event_hook`, `CpuTimes`, `CpuStatHook`, `set_cpu_stat_hook`, `clear_cpu_stat_hook`, `set_process_hooks`, `clear_process_hooks`, `CurrentPid`, `PidExists`, `CONTROLLERS` | 23 |

Total actual: **370 tests de host** en `src/` (los tests de imagen real de
`ext4-ro` viven en `libs/ext4-ro/tests` y se ejecutan con el workspace). La
caché de directorios de ext4 añadió 4 tests; el cambio de VFS/mount/tmpfs/
permisos sumó 36 tests, cgroup2 pasó de 16 a 23 y la integración de `lo`/`eth0`
en sysfs, `/proc/<pid>/ns` en procfs y `tty0` en devtmpfs añadió cobertura en
esos módulos.

## Contratos con el kernel y reglas de dependencia

Dependencias del crate:

```text
kernel-fs -> kernel-abi   (Errno, Ino, Mode, OpenFlags, Off)
          -> kernel-core  (KernelError, KernelResult, SpinLock)
          -> ext4-ro      (path ../../libs/ext4-ro)
```

Puntos de integración con `kernel`:

- `kernel/src/vfs/` monta `/` (tmpfs), `/dev` (devtmpfs), `/proc`,
  `/mnt` (ext4), `/host` (9p), `/overlay` y las vistas del initramfs en `/usr`,
  `/lib` y `/lib64`; `mount` resuelve `ext4` por nombre con
  `block_device_from_source` y `mount_9p` compone `NinePFs`.
- `kernel/src/virtio_blk.rs` implementa `BlockDevice` sobre virtio-blk,
  expone `is_writable`/`write_blocks` con el camino `REQ_OUT` y registra
  `vda`/`vdaN` en devfs; el adaptador `Ext4Device` lo conecta con `ext4-ro`.
- `kernel/src/virtio_9p.rs` implementa `NinePChannel` sobre virtio-9p legacy y
  pasa el mount tag a `NinePFs`; el montaje se hace en `/host` con
  `MountFlags::empty`, de modo que el VFS reenvía las mutaciones al share.
- `kernel/src/proc_backend.rs` implementa `ProcBackend` y lo instala antes de
  crear el punto de montaje de `/proc`.
- `kernel/src/pty.rs` intercepta `/dev/ptmx` y `/dev/pts/N` antes de recorrer
  el VFS; `DevFs` solo publica el nodo `ptmx` y el directorio `pts/`.
- `kernel/src/page_cache.rs` usa `Inode::cache_id`, el hook de modificación
  para invalidar páginas de tmpfs, `Inode::cache_sharable` para decidir si un
  mapeo read-only puede compartir el frame cacheado o necesita una copia
  privada, y `Inode::shared_writable` para habilitar y hacer writeback de los
  mapeos `MAP_SHARED` escribibles. El page cache y sus pins no viven en este
  crate.

Contratos que no deben romperse:

- `Inode`: las operaciones no soportadas devuelven `NotSupported` (`ENOSYS`)
  por defecto; los xattrs usan `EOPNOTSUPP` y un driver read-only solo
  implementa lo que puede servir. Los getters de metadatos devuelven
  `0/0/1/cero`; `set_parent` es no-op y `materialize_upper` devuelve
  `NotSupported` por defecto. tmpfs
  implementa `mknod`, `symlink`, `hard_link`, `take_child`, `put_child`,
  `set_parent`, `add_link`, `drop_link`, `set_mode`, `set_owner`, `set_times` y
  los cuatro métodos de xattr; overlay implementa `materialize_upper`,
  `symlink`, `hard_link`, `take_child`/`put_child`, `set_parent` y
  `set_mode`/`set_owner`/`set_times`/xattrs con copy-up; ninep implementa
  `lookup`/`readdir`/`read`, las mutaciones de namespace y datos
  (`create`/`mkdir`/`mknod` REG/FIFO/`unlink`/`rmdir`/`symlink`/`hard_link`/
  `rename`/`write`/`truncate`) y `set_mode`/`set_owner`/`set_times`, pero deja
  los xattrs en `NotSupported`. vfat implementa FAT12/16/32 RW con LFN;
  devpts solo permite metadata mutable de esclavos; cpio, devfs, procfs y sysfs
  heredan los defaults. ext4 sirve lectura y, en montajes RW, datos, namespace,
  metadatos (`set_mode`/`set_owner`/`set_times`), `mknod` y xattrs persistentes
  mediante `ext4-ro::Ext4::set_inode_*`/`set_xattr` (getters `uid`/`gid`/
  `atime`/`mtime`/`ctime` desde el `InodeSlot`; `EROFS` en RO).
- `FileSystem::mount(source, flags)` devuelve el inodo raíz de una instancia.
  `MountFlags` es interno del kernel; la traducción desde `MS_*` se hace en
  `kernel/src/vfs/`.
- `BlockDevice`: lecturas síncronas y escritura opcional (`is_writable`,
  `write_blocks` con default `EROFS`, `flush` no-op); buffer no vacío y
  múltiplo del tamaño de bloque. El registro de devfs publica cada dispositivo
  como `S_IFBLK | 0o660`; el camino de fichero sobre `/dev` sigue siendo de
  solo lectura y los filesystems usan la interfaz de bloque directamente.
- `NinePChannel`: `request(&self, request, response) -> KernelResult<usize>`
  serializa un mensaje y devuelve la respuesta; `NinePFs::new` negocia
  `9P2000.L` y adjunta el `tag` como raíz. Los mensajes malformados se
  convierten en `Corrupted`, nunca en pánico, y el cliente envía `Twrite` con
  el troceado de `msize - 23`.
- `Inode::cache_id`: solo tmpfs, ext4 y CpioFs exponen identidad de caché;
  devfs, procfs, sysfs, overlay y 9p devuelven `None`. Los hard links de tmpfs
  comparten el mismo `cache_id`; los cambios de metadata no invalidan páginas.
  `Inode::filesystem_id` identifica el montaje aunque no haya caché (9p y
  ext4 lo exponen) y `Inode::relative_path` permite a los drivers nativos resolver el
  destino de `rename`/`hard_link`.
- Rename: el kernel delega en `Inode::rename`; el default compone
  `take_child`/`put_child` y `set_parent` sobre el mismo filesystem, y 9p lo
  sobrescribe con un único `Trenameat`. `link` y `rename` comparan
  `filesystem_id` y devuelven `EXDEV` fuera del montaje. En overlay el rename de
  ficheros hace copy-up y deja whiteout del nombre anterior; el de directorios
  devuelve `EXDEV`.
- `Inode::cache_sharable`: `false` por defecto. `CpioInode` y los `Ext4Inode`
  de montajes read-only devuelven `true` porque son inmutables; un ext4 RW
  devuelve `false` hasta que exista invalidación atómica de pins. tmpfs
  mantiene `cache_sharable = false` pero declara `shared_writable = true`.
- `Inode::shared_writable`: `false` por defecto; solo `TmpInode` devuelve
  `true`. Habilita `MAP_SHARED|PROT_WRITE` en el kernel: las VMAs `MAP_SHARED`
  comparten las páginas del page cache con pin por PTE y el kernel escribe de
  vuelta al inodo al desmapear, al reapear (`reset_slot`) y en `msync`,
  recortando al tamaño actual. La coherencia fina con `write(2)`/`truncate(2)`
  concurrentes está limitada por la invalidación que salta páginas pinneadas.
- `ProcBackend`: métodos baratos y sin bloqueo; cada consulta devuelve una
  instantánea propia.
- `set_console_io`: instalación única; la segunda llamada devuelve
  `AlreadyExists` y, sin callbacks, `console`/`tty` responden `ENXIO`.

Reglas de dependencia:

- Prohibido depender de `kernel`, `kernel-drivers`, `kernel-net`, `kernel-gfx`,
  `kernel-user` o `kernel-tools`.
- Sin `unsafe` (`#![forbid(unsafe_code)]`), sin `std` fuera de tests y sin
  crates externos.
- Sin I/O de hardware, interrupciones, DMA ni syscalls; eso pertenece a
  `kernel-core`/`arch` y a `kernel`.
- Las definiciones ABI de userspace viven en `kernel-abi`; aquí se consumen.

## Tests host y smokes QEMU

Comandos locales:

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```

Cobertura de host: paths, VFS, montajes, tmpfs (crear/leer/escribir, sparse,
truncate, readdir, errores, identidad de caché, `mknod` de ficheros/FIFOs y
xattrs), procfs (incluidos `ns/{mnt,uts}`), devtmpfs (nodos fijos incluido
`tty0` y registro de bloque), contrato de
bloque, MBR/GPT, ext4 on-disk, adaptador ext4 (incluida imagen sintética con
metadatos persistentes, xattrs, `mknod` y `EROFS`), vfat FAT12/16/32 con LFN,
devpts, btrfs, 9P2000.L (handshake,
walk, read, readdir, create/write/truncate, mkdir/mknod/symlink/readlink,
hard link/rename, setattr, fsync, errores y mensajes malformados), overlay
(whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links y rename de
ficheros) y sysfs. Los enlaces, metadatos, FIFOs, `dirfd`, xattrs y `flock` se validan desde
`kernel` (`vfs/tests.rs`, `syscall/tests.rs`, `fd/tests.rs`) y los smokes
`fsmeta`, `fsat`, `xattrflock`, `mknod`, `partition`, `9p` y `overlay`; los
tests de integración de filesystem real no viven aquí.

Smokes relevantes, desde la raíz del workspace:

```bash
python3 repos/kernel-tests/qemu/ext4-smoke.py esp
python3 repos/kernel-tests/qemu/ext4-rw-smoke.py esp
python3 repos/kernel-tests/qemu/partition-smoke.py esp
python3 repos/kernel-tests/qemu/overlay-smoke.py esp
python3 repos/kernel-tests/qemu/fsmeta-smoke.py esp
python3 repos/kernel-tests/qemu/fsat-smoke.py esp
python3 repos/kernel-tests/qemu/xattrflock-smoke.py esp
python3 repos/kernel-tests/qemu/mknod-smoke.py esp
python3 repos/kernel-tests/qemu/9p-smoke.py esp
python3 repos/kernel-tests/qemu/filemap-smoke.py esp
bash repos/kernel-tests/qemu/boot-smoke.sh esp
bash repos/kernel-tests/qemu/matrix-smoke.sh
```

| Smoke | Qué valida | Requisitos |
|---|---|---|
| `ext4-smoke.py` | Imagen ext4 real de 16 MiB, `ls /mnt` y `cat /mnt/hello.txt`; exige `kernel: ext4 mounted` | `mkfs.ext4` |
| `ext4-rw-smoke.py` | Imagen ext4 real de 16 MiB, remount RW y fixture `ext4rw`: create/write/mkdir/rename/append/truncate/hard link/symlink/unlink/rmdir; el host verifica con `debugfs` y `e2fsck -fn` | `mkfs.ext4`; `debugfs`/`e2fsck` opcionales para los checks de host |
| `partition-smoke.py` | MBR y GPT de 32 MiB, primera partición montada en `/mnt`; con busybox, `/dev/vda1` como block special file y montaje por fuente en `/mnt2` | `sfdisk`, `sgdisk`, `mkfs.ext4`; busybox opcional para los checks de bloque |
| `9p-smoke.py` | Virtio-9p legacy y 9P2000.L RW en `/host`: lectura, create/mkdir/symlink/hard link/FIFO/rename/chmod/truncate y verificación del share en el host | QEMU con `virtio-9p-pci`; busybox (`bb` y `bb sh`) |
| `overlay-smoke.py` | `/overlay`: lower, copy-up con `echo >`, `ln -s`/`readlink`, `chmod`/`chown`/`touch -d`, `setfattr`/`removexattr`, hard links/`nlink`, rename de ficheros y whiteout tras `rm` | `userland/build/busybox` |
| `fsmeta-smoke.py` | tmpfs: `mkdir -p`, `dd`, `ln`, `ln -s`, `chmod`, `chown`, `mv`, `stat`, `readlink` y `touch -d`; exige `600:1000:1000:2`, `symbolic link`, target `a` y mtime `1234567890` | `userland/build/busybox` |
| `fsat-smoke.py` | `dirfd` real: `openat`/`newfstatat`/`mkdirat`/`symlinkat`/`readlinkat`/`linkat`/`renameat`/`fchmodat`/`fchownat`/`utimensat`/`unlinkat`; exige `EBADF`/`ENOTDIR` y que una ruta absoluta ignore el descriptor | Ninguno (fixture propio) |
| `xattrflock-smoke.py` | tmpfs: xattrs `user.*` y `flock` con `LOCK_NB`, `dup` y wake padre/hijo; exige `xattrflock: ok` y `xattrflock: status=0` | Ninguno (fixture propio) |
| `mknod-smoke.py` | `mknod`/`mknodat` y FIFOs: fichero regular vacío, FIFO, tipos con `newfstatat` e I/O no bloqueante; exige `mknod: ok` y `mknod: status=0` | Ninguno (fixture propio) |
| `filemap-smoke.py` | `mmap` file-backed sobre tmpfs y el `CpioFs` de `/usr`; pins compartidos con `/proc/meminfo` y `filemap: share ok` si hay `CpioFs` | Imagen con la closure dinámica |
| `boot-smoke.sh` | Arranque, consola, `/proc` y montajes base | QEMU/OVMF y ESP preparada |

`matrix-smoke.sh` ejecuta ext4 RO/RW y particiones por defecto (`EXT4=1`,
`EXT4RW=1`, `PARTITION=1`), overlay si existe busybox (`OVERLAY=1`), 9p por defecto
(`NINEP=1`) y fsmeta, fsat, xattrflock y mknod por defecto (`FSMETA=1`,
`FSAT=1`, `XATTRFLOCK=1`, `MKNOD=1`); el valor `0` omite cada uno. Los smokes
viven en `repos/kernel-tests`, no en este repo; no se debe crear un `tests/`
local.

## Límites, deuda y próximos pasos

Límites actuales:

- ISO9660 (Rock Ridge/Joliet), SquashFS (gzip/LZ4), dispositivos loop
  (`/dev/loop-control`, `LOOP_SET_FD`, `LOOP_SET_STATUS64`, `LOOP_CLR_FD`) y
  overlay están implementados y son la base del live Kavrion; el sistema
  instalado arranca con Kavrion sobre ext4 sin journal. La ISO final validada es
  `out/kavrion-live-final65/kavrion-2026.12.20-x86_64.iso` (SHA-256
  `616997ff3358909a37fbee90251b6f1ecc8ce667f5e96a9510e171d2924cb665`),
  reproducible bit a bit en `out/kavrion-live-final66/` y validada en libvirt
  (`live`, `auto` core e `installed`).
- ext4 persiste datos, namespace, `mode`/`uid`/`gid`/`atime`/`mtime`/`ctime`,
  `nlink`, `size`/`i_blocks`, xattrs (incluido `security.capability` y ACLs) y
  nodos especiales (`mknod`). Los directorios htree de profundidad 0 se
  convierten a lineales; los de mayor profundidad se rechazan. No reproduce el
  journal ni ofrece consistencia transaccional: rechaza imagenes que necesitan
  recuperacion o estan sucias y ordena datos antes que metadatos con barrier
  final por mutacion. El adaptador tiene caché de
  bloques LRU de 2 MiB (512 entradas de 4 KiB, read-ahead de 8 bloques,
  invalidación en `write_blocks`), caché de inodos por handles vivos
  (`InodeSlot` compartido con `size` atómico y entradas `Weak` en la tabla) y
  caché de directorios por montaje (`dir_cache.rs`, entradas `Ready`/`Pending`
  y parciales, LRU acotada a 16384 entradas, `DirLookup::Hit`/`Pending`/
  `Absent`, invalidación en `rename`); las mutaciones usan las APIs por inodo
  de `ext4-ro` y las lecturas regulares por descriptor pasan por el page
  cache read-through de `kernel`. Solo los montajes ext4 RO siguen siendo
  `cache_sharable`.
- El parser de particiones solo lee tablas primarias: MBR extendido devuelve
  `NotSupported`; GPT limita a 256 entradas de hasta 4096 bytes.
- devtmpfs mantiene once nodos de carácter (con `tty0` como alias de consola
  `4:0`), `pts/` y el registro global de bloques; no hay hotplug/`uevent`,
  modelo de dispositivos ni major/minor reales. Los nodos de bloque aceptan
  lectura/escritura alineada a 512 bytes cuando el dispositivo lo permite (los
  dispositivos virtio-blk se registran escribibles para `e2fsck`);
  `random`/`urandom` no son CSPRNG.
- vfat cubre FAT12/16/32 read-write con 512 bytes por sector, LFN UTF-16LE,
  subdirectorios, create/unlink/rmdir/rename, FAT espejo, FSInfo/flush y
  `statfs`; sin exFAT/NTFS, symlinks, hard links, xattrs ni nodos especiales.
  `set_owner` queda en memoria del handle y `set_mode` refleja `READ_ONLY` en
  disco.
- devpts (`DevPtsFs`) expone `/dev/pts`, `ptmx` (5:2) y esclavos 136:N sobre la
  capa PTY nativa; `uid`/`gid`/modo de esclavos son mutables, `read`/`write`
  devuelve `ENXIO` y las mutaciones de namespace/`truncate` devuelven `EROFS`.
- 9p es read-write desde F3.3-c: cubre create/mkdir/mknod (REG/FIFO),
  unlink/rmdir, symlink/readlink, hard links, rename (`Trenameat`), write,
  truncate, metadatos, `Tfsync` y `Tstatfs` para capacidad real. Siguen sin
  soporte los xattrs y `mknod` de char/block/socket; `fsync` llega por
  `Inode::sync()` y `UTIME_NOW` usa la hora real. Los wrappers creados antes de
  un rename quedan obsoletos. `msize` máximo 8192,
  `Twalk` de 16 componentes, sin caché (`cache_id = None`) y sin virtio-fs. El
  montaje se hace en `/host` al arrancar; no hay opción 9p en `mount(2)`.
- procfs depende del backend del kernel para los datos vivos; sin él mantiene
  un árbol estático. `loginuid`/`uid_map`/`limits` son sintéticos y funcionan
  con o sin backend. `MemTotal` es una cota inferior, `PageTables`/`Buffers`
  quedan a 0 y `starttime` es 0.
- overlay soporta whiteouts, copy-up de datos/metadatos/xattrs, symlink,
  hard links, rename de ficheros y `chmod`/`chown`/`utimensat`; el rename de
  directorios devuelve `EXDEV`, los alias lower no copiados no se unifican y no
  hay ACLs, opaque dirs, `redirect_dir` ni workdir transaccional. El prefijo
  `.wh.` está reservado.
- btrfs solo sonda el superbloque; LUKS y btrfs real quedan fuera del MVP.
  sysfs publica los cinco tty del replay, block desde devfs, `tpm0`, `lo`/`eth0`
  y los evdev desde los hooks de net/input (con fallback de laboratorio),
  symlinks `/sys/class/...` y `/sys/dev/{char,block}`; no hay hotplug físico,
  pero el registro de input/net se refleja en cada consulta. `uevent` es
  escribible y notifica al hook `set_uevent_hook`, que el kernel registra en
  `kernel/src/net/uevent.rs` para emitir por netlink; el snapshot de
  `NETLINK_KOBJECT_UEVENT` incluye `lo`/`eth0` y los `eventN` registrados, y
  el inventario de `ROUTE` también vive en `kernel`. El kernel alinea el primer
  campo de `/proc/self/mountinfo` con `statx(STX_MNT_ID)` y `F6`/login están
  validados (`tecnica/02-filesystems.md` §9).
- El VFS no tiene dentry cache global (ext4 mantiene su `DirCache` por montaje);
  `openat2` vive en `kernel` y acepta los
  `RESOLVE_*` conocidos (máscara `0x3f`, rechaza `BENEATH` e `IN_ROOT`
  simultáneos, contención best-effort); `fsopen` admite `tmpfs`, `proc` y
  `sysfs`. El path walk resuelve symlinks
  (`MAX_SYMLINKS` = 40, `ELOOP`) y tiene variantes `nofollow`
  (`lstat`/`readlink`/`O_NOFOLLOW`). Los permisos POSIX DAC existen en
  `kernel-fs` (`Credentials`/`AccessMode`/`InodeMeta`, root/capabilities/sticky,
  variantes `*_as`); `kernel` ya las usa mediante `src/vfs/permissions.rs`
  (  mapeo de credenciales del proceso) y `kernel` aplica el `umask` en
  `open(O_CREAT)`/`creat`, `mkdir`/`mkdirat` y `mknod`/`mknodat` (más el inodo
  `S_IFSOCK` de `AF_UNIX`). Los locks POSIX
  y `flock` los valida `kernel` (los POSIX como no-op sin conflictos).
  tmpfs crea ficheros regulares/FIFOs con `mknod` y guarda xattrs `user.*`;
  `dirfd` y `flock` se implementan en `kernel` sobre `cache_id`/`FileObject`.
  tmpfs y devfs crean symlinks y hard links (tmpfs); `readlink` lo compone el
  kernel con `size()` + `read`; el rename usa `take_child`/`put_child` y no
  cruza filesystems.

Deuda y próximos pasos coherentes con F3:

1. ext4: journal replay y consistencia transaccional ante caídas (hoy se
   rechazan imagenes sucias y se ordena datos->metadatos con barrier final).
   La persistencia de metadatos/xattrs/mknod, la conversion segura de htree de
   profundidad 0 y el primitivo `write_file_at` ya estan implementados; el VFS
   sigue sin dentry cache global. vfat cubre FAT12/16/32 con LFN, subdirectorios,
   rename y flush; faltan exFAT/NTFS. ISO9660, SquashFS y loop devices ya están
   implementados y usados por el live.
2. 9p RW: ya cubre escritura, creación, enlaces, rename y metadatos (F3.3-c);
   faltan xattrs, `mknod` de char/block/socket y `fsync` desde el VFS. Después,
   virtio-fs. La deuda de servidor TCP y red externa se cubre en
   `kernel-tests`.
3. Modelo de dispositivos con major/minor reales y eventos hotplug; los nodos
   de bloque del registro de devfs ya existen (con escritura cuando el
   dispositivo lo permite) pero sin major/minor reales.
4. Overlay con rename de directorios, workdir transaccional, ACLs y opaque
   dirs; el copy-up de datos/metadatos/xattrs, los symlinks, los hard links y el
   rename de ficheros ya están.
5. Compartición de páginas en tmpfs: ya existe para mapeos `MAP_SHARED`
   (RO/RW) vía `shared_writable = true` y writeback al desmapear/`msync`; falta
   seguimiento fino de páginas sucias e invalidación atómica para `write(2)`
   concurrente, y `cache_sharable` sigue reservado a inodos inmutables.
6. Permisos POSIX: implementados en `kernel-fs` (helpers DAC y variantes
   `*_as`) y ya usados por `kernel` (`vfs/permissions.rs`); el `umask` se
   aplica en `kernel` a la creación de ficheros, directorios y nodos (y al
   inodo `S_IFSOCK` de `AF_UNIX`). La resolución de
   symlinks (`MAX_SYMLINKS` = 40) ya está en el path walk, y `mknod`/FIFOs,
   `dirfd`, xattrs y `flock` ya están cubiertos entre este crate y `kernel`,
   igual que la creación de enlaces, el rename de ficheros y `readlink`
   (incluidos los symlinks de devtmpfs).
7. btrfs RO real (chunk tree, root tree y subvolúmenes) y sysfs conectado a
   los registros vivos de dispositivos/hotplug (el hook de `uevent`, los
   symlinks de clase y la clase `tpm` ya están).
8. Integración de `xpm`/`xpkg` sobre la superficie local cerrada en F3.1-a,
   F3.1-b y F3.1-c y sobre la escritura real de 9p (F3.3-c), a la espera de
   la deuda de journal/caché de ext4 RW y de servidor TCP para el transporte de paquetes.

Pendientes del workspace: la identidad Kavrion (`kernel-abi::identity`,
`SYSNAME=Linux`, release `0.1.0-kavrion`), el tiempo de arranque (caché de
directorios de ext4; QEMU/OVMF/KVM de ~41 s a ~28 s de pared) y `xinstall`
(validación post-instalación y autoinstalación `cidata`) quedaron cerrados el
2026-12-17. El live Kavrion real (ISO9660/SquashFS/loop/overlay, initramfs live
y KBI UEFI) y el ciclo `xinstall` se cerraron después: la ISO final
`out/kavrion-live-final65/kavrion-2026.12.20-x86_64.iso` (SHA-256
`616997ff3358909a37fbee90251b6f1ecc8ce667f5e96a9510e171d2924cb665`) es
reproducible bit a bit (`out/kavrion-live-final66/`) y pasó libvirt `live`,
`auto` core e `installed`; la autoinstalación core bajó a ~12 min 20 s (ciclo
`--phase all` 13 min 25 s) tras amortiguar la extracción de `xpm` con
`BufWriter` de 1 MiB y bins por tamaño en el heap del kernel
(`free-list-alloc`). Correcciones de kernel-fs cubiertas por tests: ACL POSIX
en ext4-ro (`system.posix_acl_access/default` con nombre vacío y bloque
externo), inserción de directorios ext4-ro desde el final, caché de ausencias,
barreras diferidas con volcado al soltar el último inodo del montaje y rutas
rápidas de creación; `readlinkat(fd, "", ...)` sobre `O_PATH`, liberación de
locks OFD al cerrar descriptores y `unshare(CLONE_NEWPID)` modelado se cerraron
en `kernel`. Los sockets ICMP `SOCK_DGRAM`/`SOCK_RAW` y `ping_group_range`
funcionan; faltan los errores ICMP completos. Límites conocidos: DNS externo
no verificable en el entorno, LUKS/btrfs fuera del MVP, Warning/taint
old-kernel de systemd por la versión numérica `0.1.0` y limitaciones de
polkit/ACL de journal. El E2E interactivo full/Hyprland con `final65` completó
paquetes/AUR y provisión (el wrapper de 3 h agotó el tiempo en `x setup --user`
y la finalización se completó manualmente); el disco instalado arranca con
SDDM activo y el login gráfico Hyprland vía SDDM funciona con contraseña y con
autologin (Hyprland 0.57.2 + Quickshell), tras resolver el bus de usuario
`dbus-broker` y los sockets Unix/inotify afectados. Quedan pendientes el
release firmado y el hardware físico UEFI/Secure Boot/TPM.

## Documentos relacionados y mantenimiento

- [`../README.md`](../README.md): índice del repositorio y enlaces a `docs/`.
- [`tecnica.md`](tecnica.md): índice de los dominios técnicos.
- [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md),
  [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) y
  [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md):
  diseño, comportamiento por driver y límites.
- [`estructura.md`](estructura.md): árbol, módulos y límites de dependencia.
- En el workspace, `repos/kernel-tests/docs/` y
  `repos/kernel-tests/qemu/README.md` documentan los smokes y sus requisitos.

Al cambiar este repo:

1. Si añades un módulo, actualiza el mapa de módulos de este índice y el de
   `estructura.md`.
2. Si añades tests, actualiza el recuento y la columna de verificación; el
   número vigente se obtiene de los `#[test]` de `src/`.
3. Si añades un smoke, enlaza el script y sus variables en la tabla de tests.
4. No dupliques en este índice el diseño de `tecnica/` ni el árbol de
   `estructura.md`; enlaza el documento y la sección concreta.
5. Verifica que los enlaces relativos a `../src/` siguen existiendo y que no se
   introducen rutas locales ni dependencias nuevas.

Licencia: doble GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Copyright (C) 2026 Kavrion - X - Xscriptor.
