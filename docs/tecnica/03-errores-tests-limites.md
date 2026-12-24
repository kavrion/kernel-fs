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
| `vfs::tests::*` + `vfs/tests/{walk,permissions,mount_api}.rs` + `vfs/permissions.rs` | 45 | resolución, symlinks y chroot, montajes anidados, `ro`, sobremontaje, bind de directorio/fichero y recursivo, `MS_REMOUNT`/`MS_MOVE`, umount normal y detach, identidad de caché y snapshots; walk con permisos (search), DAC owner/group/other, grupos suplementarios, root/capabilities, execute bits, open/create/write/truncate, sticky/rename, `open_as`/`resolve_as`; namespaces clonados aislados, atributos recursivos, árboles detached y `mount_fs_with_data` con opciones tmpfs |
| `mount::tests::*` + `mount/attrs.rs` | 19 | flags y máscara mutable, cobertura de prefijos y de componentes, IDs únicos, bind/move sobre `MountPoint` y montajes anidados; `MOUNT_ATTR_*`, `MountAttrUpdate`, atime, máscaras disjuntas y rechazos (`IDMAP`/bits desconocidos) |
| `tmpfs::tests::*` + `tmpfs/tests/{options,size}.rs` + `tmpfs/options.rs` | 38 | crear/leer/escribir, sparse, truncate, readdir, errores, identidad de caché, `shared_writable`/`cache_sharable`, `mknod` de ficheros/FIFOs y xattrs (`user.*`, flags, límites, hard links y `ENODATA`); parseo `mode=`/`size=` (octal, K/M/G binario, duplicados, inválidos), aplicación a la raíz, contabilidad de bytes vivos, `ENOSPC`, `EFBIG` antes del cargo, shrink/unlink/hard links, `with_mount_data` y timestamps con avance de reloj (`wall_clock_timespec`, create/write/truncate/set_times y mutaciones de directorio) |
| `cpio_fs::tests::*` | 8 | índice por prefijo, inos deterministas, `cache_id`, symlinks, `EROFS` |
| `procfs::tests::*` | 15 | backend dinámico, `self`, readlink, fallback, offsets, `EROFS`, VFS `ro`, `proc_sys` incluido hostname/domainname y seguimiento VFS de `/proc/self/exe` |
| `procfs::fdinfo_tests::*` | 4 | formato `pos:`/`flags:`/`mnt_id:`/`ino:`/`Pid:`, listado dinámico, `lookup` de fd cerrado y contenido del backend |
| `procfs::login_node_tests::*` | 4 | `uid_map` del namespace inicial, filas de `limits`, ciclo leer/truncate/escribir de `loginuid` y `EROFS` del resto |
| `devfs::tests::*` + `devfs::tests::symlink::*` + `devfs::nodes::tests::*` | 27 | árbol y modos de nodos (once nodos, con `tty0` de consola `4:0`), null/zero/full, random, callbacks de consola, `ENXIO`, mutaciones, registro de bloque y de carácter anidado, lectura por sectores, `EROFS`, `readdir` dinámico, validación de nombres y metadata mutable (`set_mode`/`set_owner`); 7 tests de symlinks (creación, payload, metadatos, follow/nofollow y cadenas en VFS, duplicados y colisiones en ambos sentidos, nombres/targets inválidos, poda en directorios dinámicos, `unlink`/`rmdir` y reset) y el test de `tpm0` (`10:224`) |
| `devpts::tests::*` | 4 | montaje por VFS, `ptmx`/esclavos, deferencia a la capa PTY, metadata mutable de esclavos y mutaciones `EROFS` |
| `char::tests::*` | 2 | tokens de mapping (retain/release por página) y validación de nombres |
| `ext4::tests::*` | 7 | magic, geometría, offsets, extents, `mount_ro` |
| `ext4_fs::tests::*` | 16 | adaptador de dispositivo, caché de bloques del dispositivo (aciertos, read-ahead, fallback, escritura diferida hasta barrera y actualización de entradas cacheadas), modos de montaje, mapeo de errores, imagen ext4 sintética con lookup real, metadatos/xattrs/`mknod` persistentes, aislamiento entre montajes, `EROFS`, dispositivo sin cambios, lecturas cacheadas, coherencia de inodo/tamaño/metadatos entre handles tras `write`/`truncate` y mutaciones del adaptador verificadas con `e2fsck -fn` sobre una imagen real |
| `ext4_fs::block_cache::tests::*` | 7 | aciertos y read-ahead de bloques contiguos, lecturas sub-bloque, fallback al final del dispositivo, invalidación exacta por rangos, troceo de rangos mayores, escritura diferida con `flush_dirty` y volcado de entradas sucias al expulsar |
| `ext4_fs::inode_cache::tests::*` | 3 | slots compartidos/refrescados por inodo, visibilidad de actualizaciones con tamaño atómico y retirada de la entrada `Weak` al soltar el último handle |
| `ext4_fs::dir_cache::tests::*` | 5 | `DirLookup::Hit`/`Pending`/`Absent`/no cacheado, invalidación de directorio con devolución del presupuesto, expulsión LRU al superar el presupuesto, rechazo de directorios mayores que el presupuesto y resolución perezosa/parcial sin ausencias falsas |
| `ext4_fs::meta::tests::*` | 3 | merge de modo conservando `S_IFMT`, conversión de tiempos/`dev_t` y mapeo de errores xattr |
| `btrfs::tests::*` | 7 | magic, geometría, offsets, `mount_ro` |
| `ninep::tests::*` | 22 | handshake, `msize` acotado, attach, walk anidado, read/readdir, create/write/truncate, mkdir/mknod/symlink/readlink, hard link/rename, setattr, fsync, `Tclunk` en error, `Rlerror`, respuestas malformadas y versión no soportada |
| `overlay::tests::*` | 39 | lower RO, upper RW, whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links, rename de ficheros, rollback, merge, directorios, errores y `RDONLY` |
| `sysfs::tests::*` + `sysfs::uevent::tests::*` + `sysfs::replay_tests::*` + `sysfs::tpm_tests::*` + `sysfs::input_tests::*` + `sysfs::net_tests::*` + modelos input/net | 39 | clases tty/block/net/input/tpm/drm, symlinks de clase y `/sys/dev/{char,block}`, catálogo dinámico de input (`event0..event7`, capacidades reales, tope, vaciado, fallback) y net (atributos estándar, `speed`, vaciado, fallback), los cinco tty del replay, `tpm0` (`10:224`, versión 2), `card0`/`renderD128` con padre virtio `device/`, escritura/validación de `uevent` y hook, evento canónico, `EROFS`, inodos únicos y VFS |
| `cgroup2::tests::*` + `tests/{attributes,memory,pids,tree,events,cpu}.rs` | 26 | inventario de atributos, `memory.*`/`pids.*`/`cpu.*` por nodo, `max`/dígitos, `EINVAL`/`EROFS`, PIDs e hilos deduplicados, `populated` recursivo, `cgroup.events`/`populated`/`frozen`/`Removed` con hook fuera de lock, orden de `rmdir`, `pids.events` estable, `cpu.stat`/`cpu.max`/`cpu.weight`, `CgroupHandle` saturante y `CpuStatHook`, hooks de proceso y VFS |
| `block::tests::*` | 8 | CRC32, lectura por sectores/bloques, `PartitionDevice`, escritura reenviada y límites |
| `partition::tests::*` | 13 | MBR/GPT válidos, protective MBR, CRC, capacidad y errores |
| **Total** | **370** | |

## 3. Limitaciones y próximos pasos

- Los montajes viven en `MountNamespace` (clonable, con `unshare()` y registro
  inicial); `kernel` ya usa una celda de namespace por proceso (`unshare`/`setns`
  de `CLONE_NEWNS`, herencia en fork/clone y conservación en exec). La
  propagación (`MountPropagation`) se valida como no-op privado y no hay
  shared-subtrees ni restauración del montaje tapado. `MS_MOVE`, bind y
  `MNT_DETACH` viven en `Vfs`/`MountNamespace`. Las opciones `data` de
  `mount(2)` se copian en `kernel` y este crate las parsea y aplica con
  `Tmpfs::mount_with_data`/`Tmpfs::with_mount_data` (`mode=`/`size=`), y
  `kernel` ya las pasa tanto en el montaje clásico (`vfs/mount.rs` usa
  `mount_fs_with_data`) como en `fsopen`/`fsconfig` (`fd/mount.rs` aplica
  `mode=`, `size=`, `uid=`, `gid=` y `nr_inodes=`); `fsopen` admite `tmpfs`,
  `proc` y `sysfs`.
- Sin `openat2` en `kernel-fs`: vive en `kernel`, donde acepta los `RESOLVE_*`
  conocidos (máscara `0x3f`, rechaza `BENEATH` e `IN_ROOT` simultáneos y aplica
  contención best-effort); el path walk del VFS sí resuelve symlinks con
  `MAX_SYMLINKS` (40) y variantes `nofollow` (`lstat`/`readlink`/`O_NOFOLLOW`).
  `tmpfs`, devfs, overlay, procfs, sysfs y 9p crean o exponen symlinks con el
  contrato `size()` + `read`; `lookup` devuelve el inodo del enlace y es el
  walker quien lo sigue (o lo deja sin resolver con `nofollow`).
- tmpfs implementa `rename` a través de `take_child`/`put_child`/`set_parent`
  del kernel (solo mismo filesystem) y hard links con `nlink`; no hay
  validación completa de ciclos/tipos POSIX ni rename entre montajes.
- tmpfs crea con `mknod` ficheros regulares, FIFOs, sockets y nodos char/block
  con `dev_t` (emulando `null`/`zero`/`full`/`random`/`urandom`); overlay hereda
  `NotSupported` y 9p crea REG/FIFO. El `O_RDWR` de FIFO se sirve en `kernel`
  con `PipeDual`; los nodos de bloque también existen por el registro de devfs.
  La apertura y el `Pipe` compartido por inodo los implementa `kernel`
  (`fd/fifo.rs`); este crate solo aporta el inodo `S_IFIFO` y su `cache_id`.
- Los xattrs existen en tmpfs (`user.*`, 64 KiB por inodo), overlay (backing
  efectivo y copy-up) y ext4 (persistentes en ibody o bloque externo, incluidos
  `trusted.*`, `security.capability` y ACLs `system.posix_acl_*`); cpio, devfs,
  procfs y sysfs devuelven `EOPNOTSUPP` (ninep devuelve `NotSupported`), y un
  overlay sobre esos backings hereda el error. Las ACLs se almacenan como xattr
  pero el VFS no aplica enforcement de ACL POSIX.
  `dirfd`, `flock` y los locks POSIX son responsabilidad de `kernel`; aquí se
  exponen `cache_id`, el contrato de `Inode` y los helpers DAC
  (`Credentials`/`AccessMode`/`InodeMeta`, variantes `*_as`). Los permisos POSIX
  están implementados en `kernel-fs` y `kernel` ya los aplica con
  `src/vfs/permissions.rs` (credenciales del proceso, DAC en rutas y mutaciones);
  el `umask` sigue pendiente.
- Sin dentry cache global en el VFS (ext4 mantiene su `DirCache` por montaje) ni
  writeback; el page cache y los pins de `mmap` viven en `kernel`.
- tmpfs sin cuotas globales ni swap. `cache_sharable` sigue en `false`, pero
  `shared_writable = true` habilita la compartición de páginas en mapeos
  `MAP_SHARED` con writeback al inodo al desmapear o en `msync`; no hay
  seguimiento de páginas sucias ni coherencia fuerte con `write(2)`/`truncate(2)`
  concurrentes sobre páginas pinneadas.
- btrfs solo sonda y LUKS/btrfs real quedan fuera del MVP; falta el recorrido
  real de btrfs.
- ext4 escribe datos y namespace sobre dispositivos escribibles y persiste en
  disco metadatos (`set_mode`/`set_owner`/`set_times`), xattrs (incluidos
  `trusted.*`, `security.capability` y ACLs `system.posix_acl_*`) y `mknod`
  (REG/FIFO/char/block/socket con `dev_t` en `i_block[0]`) mediante
  `ext4-ro::Ext4::set_inode_*`/`set_xattr`; el `InodeSlot` se actualiza con el
  inodo devuelto. `set_mode` conserva `S_IFMT`, `set_times` trata `None` como
  `UTIME_OMIT` y los setters devuelven `EROFS` si el dispositivo es de solo
  lectura; el kernel corta antes las rutas `RDONLY` con `EROFS`. El adaptador
  tiene caché de bloques LRU de 2 MiB (512 entradas de 4 KiB, read-ahead de 8
  bloques/32 KiB, escritura diferida en caché con volcado coalescido en
  `barrier` y bypass >= 64 KiB), caché de inodos con `Weak<InodeSlot>` (los
  slots los poseen handles y caché de directorios; `release` retira la entrada
  débil al soltar el último handle) y caché de directorios por montaje
  (`dir_cache.rs`, entradas `Ready`/`Pending`, 16384 entradas con LRU,
  `DirLookup::Hit`/`Pending`/`Absent`, entradas parciales y resolución perezosa
  en `lookup`, invalidación en mutaciones); `lookup` la consulta y `readdir` la
  siembra con el listado. El VFS sigue sin dentry cache global; `write`/
  `truncate` actualizan el slot y notifican el page cache. `ext4-ro` reutiliza
  el bloque de tabla de inodos y las mutaciones usan sus APIs por inodo. Sin
  journal/replay (las imágenes con `INCOMPAT_RECOVER` o sucias/error se rechazan
  con `EIO`); los htree de profundidad 0 se convierten a lineales y los de
  profundidad mayor y los xattrs `EA_INODE` se rechazan con `NotSupported`; los
  nanosegundos no se persisten; un solo dispositivo por montaje.
- vfat cubre FAT12/16/32 read-write con 512 bytes por sector, LFN UTF-16LE,
  subdirectorios, create/unlink/rmdir/rename, FAT espejo, FSInfo y flush;
  `statfs` recorre la FAT. Sin exFAT/NTFS, symlinks, hard links, xattrs ni nodos
  especiales; `set_owner` queda en memoria del handle y `set_mode` refleja
  `READ_ONLY` en disco; `cache_id` es `None`.
- devpts expone `/dev/pts`, `ptmx` (5:2) y esclavos 136:N sobre la capa PTY
  nativa; `uid`/`gid`/modo de esclavos son mutables, `read`/`write` devuelve
  `ENXIO` y las mutaciones de namespace/`truncate` devuelven `EROFS`.
- overlay funciona sobre dos `InodeRef` y soporta whiteouts, copy-up de datos/
  metadatos/xattrs, symlink, hard links, rename de ficheros y
  `chmod`/`chown`/`utimensat`; le faltan workdir transaccional, ACLs, opaque
  dirs, redirect_dir, rename de directorios y la unificación de alias lower no
  copiados. El rename de directorios devuelve `EXDEV`.
- Sin hook de `poll` en el VFS: la readiness de ficheros y pipes la calcula
  `kernel` sobre los objetos de fd. Sin locks POSIX ni ioctl.
- procfs depende del backend del kernel para los datos vivos; sin él cae al
  árbol estático. `/proc/<pid>/ns/{mnt,uts}` solo existe con backend y PID vivo;
  los enlaces mágicos `mnt:[id]`/`uts:[id]` se resuelven en `kernel` (resolución
  de paths y `access`), no en este crate. No hay `siginfo`, RSS exacto ni
  contadores completos.
- devtmpfs publica once nodos fijos de carácter (incluido `tty0` como alias de
  consola `4:0`) pero no tiene hotplug/`uevent` ni modelo de dispositivos: los nodos de
  bloque del registro global se publican y retiran de inmediato, pero sin
  major/minor reales y siempre de solo lectura. `random`/`urandom` no son
  criptográficos. Los PTY reales viven en `kernel` (`pty`), no en este driver.
  Los nodos fijos, dinámicos, de bloque, symlinks y directorios implementan
  `set_mode`/`set_owner` sobre `DeviceMeta` atómico (el tipo se conserva). Los
  symlinks dinámicos se crean con `Inode::symlink`, se leen con `size()`+`read`
  (follow/nofollow en el VFS) y se eliminan con `unlink`; `rmdir` rechaza
  symlinks con `ENOTDIR`. Siguen sin soporte `create`, `mkdir`, `hard_link`,
  `rename` y `mknod` en devtmpfs, y `unlink`/`rmdir` sobre nodos fijos, de
  bloque o de caracteres devuelve `NotSupported`. El registro de symlinks es
  global como el de bloque/caracteres; los enlaces bajo directorios dinámicos
  se podan al desaparecer el directorio y `reset_symlinks()` limpia la tabla en
  tests.
- 9p es read-write desde F3.3-c: cubre create/mkdir/mknod (REG/FIFO),
  unlink/rmdir, symlink/readlink, hard links, rename (`Trenameat`), write,
  truncate, metadatos y `Tfsync`. Siguen sin soporte los xattrs, `mknod` de
  char/block/socket y `fsync` desde el VFS; `UTIME_NOW` fija la época y los
  wrappers creados antes de un rename quedan obsoletos. `msize` máximo 8192,
  `Twalk` de 16 componentes, `cache_id = None` y sin page cache. El transporte
  virtio-9p legacy vive en `kernel`; no hay virtio-fs. El montaje se hace en
  `/host` al arrancar, no desde `mount(2)`.
- Próximos pasos: journal/replay y consistencia transaccional ante power-cut
  en ext4 RW, htree de mayor profundidad/`EA_INODE`, virtio-fs, y completar
  controles/hotplug de devtmpfs y sysfs. La persistencia de metadatos/xattrs/
  `mknod` de ext4 vía `ext4-ro` y la conversión segura de htree de profundidad
  0 ya están implementadas; la caché de directorios (`dir_cache.rs`) también, y
  el VFS sigue sin dentry cache global. F3.3-a/b/c ya cerraron los nodos de
  bloque, el 9p RO y el 9p RW; `xpm`/`xpm-aur` están integrados.
- `sysfs` publica un inventario sintético con `/sys/class/<class>/<device>` y
  `/sys/dev/{char,block}/MAJ:MIN` como symlinks relativos, incluidos los cinco
  tty del replay y `lo`/`eth0` en `net` (`ifindex`/`type`/`address` y `uevent`
  `INTERFACE`/`IFINDEX`); `tty0` no se publica aquí, solo en devtmpfs. Solo
  `uevent` es escribible (`0644`, acciones validadas,
  `truncate` no-op y hook `set_uevent_hook`), y el resto de mutaciones devuelve
  `EROFS` o `EINVAL`. No implementa `statfs`/`sync` dinámicos
  (`NotSupported`, igual que el resto de drivers sintéticos), no modela
  `/sys/bus`, `device` ni hotplug; la clase `tpm` publica `tpm0` (`10:224`,
  `tpm_version_major=2`). El hook de re-emisión está registrado en
  `kernel/src/net/uevent.rs`; el desajuste de IDs entre `statx` y
  `/proc/self/mountinfo` está resuelto en `kernel/src/proc_backend.rs`, y los
  bloqueos de `dev-ttyS0.device`/login (grupo netlink 2, `SCM_CREDENTIALS`,
  unicast y API de montaje) están resueltos en `kernel`/`kernel-net`.
- Límites del workspace que afectan a la capa de ficheros: btrfs real y LUKS
  quedan fuera del MVP; la identidad Kavrion (`kernel-abi::identity`,
  `SYSNAME=Linux`, release `0.1.0-kavrion`), el tiempo de arranque (caché de
  directorios de ext4, ~28 s de pared en VM) y `xinstall` (validación
  post-instalación y autoinstalación `cidata`, confirmado en la ISO online final
  del 2026-12-20) quedaron cerrados el 2026-12-17. El live Kavrion real
  (ISO9660/SquashFS/loop/overlay, initramfs live, KBI UEFI) está cerrado y
  validado en libvirt con la ISO final
  `out/kavrion-live-final65/kavrion-2026.12.20-x86_64.iso` (SHA-256
  `616997ff3358909a37fbee90251b6f1ecc8ce667f5e96a9510e171d2924cb665`),
  reproducible en `out/kavrion-live-final66/`; la autoinstalación core bajó a
  ~12 min 20 s tras amortiguar la extracción de `xpm` con `BufWriter` de 1 MiB y
  `parallel_downloads = 32`. Los sockets ICMP `SOCK_DGRAM`/`SOCK_RAW` y
  `ping_group_range` funcionan; faltan los errores ICMP completos, el DNS
  externo no es verificable en el entorno, systemd mantiene el Warning/taint
  old-kernel por versión numérica `0.1.0` y polkit/ACL de journal tienen
  limitaciones. El E2E interactivo full/Hyprland y el login gráfico SDDM están validados con `final65`; quedan pendientes el release firmado y el hardware físico UEFI/Secure Boot/TPM.
- cgroup2 es un árbol en memoria sin controladores reales: `memory.current`,
  `memory.peak`, `memory.stat`, `memory.events` y `pids.peak` son constantes o
  contadores de laboratorio; `memory.max`/`high`/`low`/`min`,
  `memory.swap.max`, `pids.max`, `cpu.max` y `cpu.weight` se guardan pero no se
  aplican. `cpu.stat` solo refleja los contadores de `CgroupHandle` o del hook
  `CpuStatHook`. `cgroup.procs`/`cgroup.threads` migran PIDs/TIDs entre nodos y
  filtran los que `pid_exists` da por muertos; `cgroup.events:populated` y
  `pids.current` cuentan solo vivos. Owner/modo por nodo y atributo permiten la
  delegación de systemd y `/proc/<pid>/cgroup` se sirve con `PidCgroupHook` y
  herencia por `ppid`. `rmdir` emite `Removed` antes de soltar el nodo y después
  los eventos `Populated` del padre; la raíz informa `populated 2` por
  compatibilidad histórica y no emite eventos de población.
