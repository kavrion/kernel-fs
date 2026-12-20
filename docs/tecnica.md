# kernel-fs — documentación técnica

**Versión:** 0.19 · **Fecha:** 2026-12-20 · **Estado:** VFS partido en
`vfs/{mod,node,file,permissions,walk,registry,tests}.rs` con permisos POSIX DAC
(`Credentials`/`AccessMode`/`InodeMeta`), variantes `*_as`, root/capabilities y
sticky; montajes partidos en `mount.rs` + `mount/{attrs,namespace,tree,tests}.rs`
con `MountNamespace` clonable (`registry`/initial/`unshare`), propagación
validada no-op, `MountAttrUpdate`/`flags_from_mount_attrs` y
`DetachedMountTree`/`OpenTree`; tmpfs partido en
`tmpfs/{mod,node,inode,options,tests}.rs` con `mode=`/`size=` (octal, K/M/G
binario, contabilidad de bytes vivos, `ENOSPC`, `EFBIG` antes del cargo);
CpioFs, procfs con `/proc/<pid>/ns/{mnt,uts}`, devtmpfs con registro global de
bloques, caracteres y symlinks dinámicos (y `tty0` como alias de consola),
devpts sobre la capa PTY, ext4 RO/RW (con `MountContext`, metadatos/xattrs/
`mknod` persistentes vía `ext4-ro`, caché de inodos `Weak<InodeSlot>`, caché de
bloques LRU con escritura diferida por barrera y coalescencia, y caché de
directorios perezosa LRU de 16384 entradas con entradas `Ready`/`Pending` en
`ext4_fs/dir_cache.rs`), vfat FAT12/16/32 read-write con LFN UTF-16LE,
timestamps de tmpfs desde `realtime_epoch` + uptime, 9p RW, overlay RW y sysfs
con `lo`/`eth0` en `net`; cgroup2 con atributos core, `memory.*`/`pids.*`/
`cpu.*`, `cgroup.events` con hook `set_event_hook` (`Populated`/`Frozen`/
`Removed`, sin locks), `cpu.stat` con `CpuTimes` y hook,
`Cgroup2Mount`/`CgroupHandle` y `pids.events` estable; 370 tests de host.

El detalle está dividido por dominio. Este archivo solo indexa; no repite
contratos ni tablas de operaciones.

## Documentos

| Archivo | Contenido | Cuándo usarlo |
|---|---|---|
| [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) | Arquitectura, mapa de módulos, contrato de `Inode` (metadatos/enlaces/xattrs/`mknod`), permisos POSIX DAC (`Credentials`/`AccessMode`/`InodeMeta`, root/capabilities/sticky y variantes `*_as`), identidad de caché e invalidación, CpioFs, resolución de paths, montajes (`MountNamespace` clonable, propagación no-op, `MountAttrUpdate`, `DetachedMountTree`/`OpenTree`) y `Vfs` sobre el namespace. | Para consumir el VFS, añadir un filesystem o depurar un path, permiso o montaje. |
| [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) | tmpfs (symlinks, hard links, FIFOs, metadatos, rename, xattrs y opciones `mode=`/`size=` con contabilidad), procfs (incluidos `/proc/<pid>/ns/{mnt,uts}`), devtmpfs (nodos de carácter con `tty0`, registro de bloque y symlinks dinámicos), devpts sobre la capa PTY, overlay, ext4 RO/RW con metadatos/xattrs/`mknod` persistentes, vfat FAT12/16/32 read-write con LFN UTF-16LE, btrfs, 9P2000.L read-write, cgroup2 (`memory.*`/`pids.*`/`cpu.*`, `cgroup.events`/hooks, `Cgroup2Mount`/`CgroupHandle`) y sysfs (`lo`/`eth0` en `net`). | Para entender o modificar el comportamiento de un driver concreto. |
| [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) | Contrato de errores, suite de host (370 tests, cgroup2 26) y limitaciones/próximos pasos. | Para validar un cambio, revisar deuda o planificar F3. |

## Regla de lectura

- `docs/README.md` es el portal: orienta, enlaza tareas y resume el estado.
- `tecnica.md` (este archivo) es el índice: elige el dominio y no duplica el
  diseño.
- `tecnica/NN-*.md` es el detalle: conserva contratos, tablas y límites.
- `estructura.md` describe el árbol de `src/`, la responsabilidad por archivo y
  dónde añadir código.

## Convenciones

- Documentación en español; identificadores y comentarios de código en inglés.
- Sin `unsafe` y sin crates externos; `std` solo en tests.
- Los errores concretos se envuelven con `KernelError::Abi(Errno::E*)`.
- Si cambia un contrato del VFS, actualiza el documento de dominio, los tests
  del módulo y `docs/README.md` en el mismo cambio.
