# kernel-fs — errores, tests y límites

Volver al [índice](../tecnica.md).

## 1. Errores

Se usa `kernel_core::KernelError`; cuando hace falta un errno concreto se envuelve
con `KernelError::Abi(Errno::E*)`. Todas las APIs públicas devuelven
`KernelResult`, sin pánicos por entradas malformadas.

## 2. Tests

| Test | Tests | Cubre |
|---|---:|---|
| `path::tests::*` | 5 | normalización, join, límites, split |
| `tmpfs::tests::*` | 16 | crear/leer/escribir, sparse, truncate, readdir, errores, identidad de caché, `mknod` de ficheros/FIFOs y xattrs (`user.*`, flags, límites, hard links y `ENODATA`); los symlinks/hard links/rename se cubren desde `vfs/tests` del kernel |
| `cpio_fs::tests::*` | 8 | índice por prefijo, inos deterministas, `cache_id`, symlinks, `EROFS` |
| `procfs::tests::*` | 9 | backend dinámico, `self`, readlink, fallback, `EROFS`, VFS `ro` |
| `devfs::tests::*` | 10 | árbol y modos de nodos, null/zero/full, random, callbacks de consola, `ENXIO`, mutaciones, registro de bloque, lectura por sectores, `EROFS`, `readdir` dinámico y validación de nombres |
| `ninep::tests::*` | 22 | handshake, `msize` acotado, attach, walk anidado, read/readdir, create/write/truncate, mkdir/mknod/symlink/readlink, hard link/rename, setattr, fsync, `Tclunk` en error, `Rlerror`, respuestas malformadas y versión no soportada |
| `vfs::tests::*` | 7 | resolución, montaje anidado, `ro`, umount, identidad de caché |
| `mount::tests::*` | 3 | flags y cobertura de prefijos |
| `ext4::tests::*` | 7 | magic, geometría, offsets, extents, `mount_ro` |
| `ext4_fs::tests::*` | 3 | adaptador de dispositivo, error de montaje, mapeo de errores |
| `btrfs::tests::*` | 7 | magic, geometría, offsets, `mount_ro` |
| `overlay::tests::*` | 39 | lower RO, upper RW, whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links, rename de ficheros, rollback, merge, directorios, errores y `RDONLY` |
| `sysfs` | 1 | nombre y `NotSupported` |
| `block::tests::*` | 6 | CRC32, lectura de sectores, PartitionDevice y límites |
| `partition::tests::*` | 13 | MBR/GPT válidos, protective MBR, CRC, capacidad y errores |
| **Total** | **156** | |

## 3. Limitaciones y próximos pasos

- Sin resolución de symlinks en el path walk ni `openat2`; `MAX_SYMLINKS` (40)
  queda reservado. `tmpfs` crea symlinks, `readlink` lo compone el kernel y
  `lookup`/`walk_mount` devuelven el inodo del enlace sin seguirlo.
- tmpfs implementa `rename` a través de `take_child`/`put_child`/`set_parent`
  del kernel (solo mismo filesystem) y hard links con `nlink`; no hay
  validación completa de ciclos/tipos POSIX ni rename entre montajes.
- tmpfs ya crea ficheros regulares vacíos y FIFOs con `mknod`; `mknod` sigue
  sin crear char/block/socket (`EOPNOTSUPP`) y el `O_RDWR` de FIFO devuelve
  `EINVAL` en `kernel`. Los nodos de bloque existen por el registro de devfs,
  no por `mknod`. La apertura y el `Pipe` compartido por inodo los implementa
  `kernel` (`fd/fifo.rs`); este crate solo aporta el inodo `S_IFIFO` y su
  `cache_id`.
- Los xattrs existen en tmpfs (`user.*`, 64 KiB por inodo) y en overlay (backing
  efectivo y copy-up); ext4, cpio, devfs, procfs y sysfs devuelven
  `EOPNOTSUPP` (ninep devuelve `NotSupported`), y un overlay sobre esos backings
  hereda el error. No hay ACLs.
  `dirfd`, `flock` y los locks POSIX son responsabilidad de `kernel`; aquí solo
  se exponen `cache_id` y el contrato de `Inode`. Siguen faltando permisos POSIX
  por proceso.
- Sin dentry cache ni writeback; el page cache y los pins de `mmap` viven en
  `kernel`.
- tmpfs sin cuotas globales, swap ni páginas compartidas: `cache_sharable`
  devuelve `false` hasta que exista invalidación atómica de pins.
- btrfs solo sonda; falta el recorrido real.
- ext4 es read-only y sin caché; no hay escritura, journal, xattrs ni ACLs. Las
  nuevas operaciones de `Inode`, los xattrs y los getters de metadata heredan
  los defaults (`ENOSYS`/`EOPNOTSUPP`/`0/0/1/cero`); el kernel devuelve `EROFS`
  en las rutas `RDONLY`.
- overlay funciona sobre dos `InodeRef` y soporta whiteouts, copy-up de datos/
  metadatos/xattrs, symlink, hard links, rename de ficheros y
  `chmod`/`chown`/`utimensat`; le faltan workdir transaccional, ACLs, opaque
  dirs, redirect_dir, rename de directorios y la unificación de alias lower no
  copiados. El rename de directorios devuelve `EXDEV`.
- Sin hook de `poll` en el VFS: la readiness de ficheros y pipes la calcula
  `kernel` sobre los objetos de fd. Sin locks POSIX ni ioctl.
- procfs depende del backend del kernel para los datos vivos; sin él cae al
  árbol estático. No hay `siginfo`, RSS exacto ni contadores completos.
- devtmpfs no tiene hotplug/`uevent` ni modelo de dispositivos: los nodos de
  bloque del registro global se publican y retiran de inmediato, pero sin
  major/minor reales y siempre de solo lectura. `random`/`urandom` no son
  criptográficos. Los PTY reales viven en `kernel` (`pty`), no en este driver.
- 9p es read-write desde F3.3-c: cubre create/mkdir/mknod (REG/FIFO),
  unlink/rmdir, symlink/readlink, hard links, rename (`Trenameat`), write,
  truncate, metadatos y `Tfsync`. Siguen sin soporte los xattrs, `mknod` de
  char/block/socket y `fsync` desde el VFS; `UTIME_NOW` fija la época y los
  wrappers creados antes de un rename quedan obsoletos. `msize` máximo 8192,
  `Twalk` de 16 componentes, `cache_id = None` y sin page cache. El transporte
  virtio-9p legacy vive en `kernel`; no hay virtio-fs. El montaje se hace en
  `/host` al arrancar, no desde `mount(2)`.
- Próximos pasos: ext4 RW con journal replay, integración `xpm`/`xpm-aur` y
  virtio-fs. F3.3-a/b/c ya cerraron los nodos de bloque, el 9p RO y el 9p RW;
  queda la deuda de servidor TCP y red externa en `kernel-tests`.
- `sysfs` devuelve `NotSupported` por diseño.
