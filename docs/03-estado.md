# Estado

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md).

- VFS, normalización de paths, montajes, tmpfs, `CpioFs`, identidad de caché y
  política `cache_sharable`/`shared_writable`, VFS partido con permisos POSIX
  DAC, namespaces de montaje clonables, atributos/árboles de montaje y tmpfs
  `mode=`/`size=`: implementados; la suite de host suma 370 tests (cgroup2 26).
- F3.1-a: tmpfs amplía la superficie local de metadatos/enlaces con
  `NodeData::Symlink`, `FileMeta` mutable (uid/gid/nlink/atime/mtime/ctime),
  hard links, rename vía `take_child`/`put_child`, `symlink`/`readlink`,
  `chmod`/`chown`/`utimensat` y `stat`/`statx` con esos campos.
- F3.1-b: tmpfs guarda xattrs `user.*` en un `BTreeMap` por inodo (compartido
  por hard links, 64 KiB de presupuesto y `ENODATA` si falta); overlay añade
  symlink y copy-up de modo/owner/tiempos con getters efectivos upper/lower.
  `dirfd`, `flock` y los locks POSIX viven en `kernel`.
- F3.1-c: tmpfs crea ficheros regulares vacíos y FIFOs con `mknod` y rechaza
  char/block/socket con `EOPNOTSUPP`; overlay añade `hard_link`,
  `take_child`/`put_child` (rename de ficheros, `EXDEV` en directorios),
  `materialize_upper` y xattrs con copy-up. La apertura de una FIFO se resuelve
  en `kernel` (`fd/fifo.rs`), que comparte un `Pipe` por inodo.
- F3.3-a: devtmpfs gana el registro global de dispositivos de bloque. Los
  nodos son `S_IFBLK | 0o660`, con inodo estable desde 256, lectura alineada a
  512 bytes sobre `BlockDevice`, `write` `EROFS` (o `EOPNOTSUPP` si el registro
  es escribible), `truncate` `EROFS`, `readdir` dinámico y validación de
  nombres. El kernel registra `vda` y `vdaN` desde MBR/GPT; no hay major/minor
  reales ni eventos hotplug.
- F4.1: registro de caracteres dinámico en `char`/`devfs` y tokens de mapping
  de dispositivo. `register_char_device("dri/card0", 226, 0, ...)` crea los
  directorios `dri` y el nodo root-only; el kernel registra el backend DRM de
  memoria al arrancar y expone `ioctl`, `poll` y `mmap` a través de
  `Inode::char_device()`. Los nodos retirados dejan de verse de inmediato y
  los tokens liberan sus páginas en `munmap`, `exec`, `exit` y `fork`.
- F6: devtmpfs soporta symlinks dinámicos (`/dev/log` ->
  `/run/systemd/journal/dev-log`). `DevDirectory::symlink` valida nombre y
  target, rechaza colisiones con nodos fijos, bloque, caracteres y symlinks,
  crea un `SymlinkInode` global (`S_IFLNK | 0o777`, `size()` = target, `read`
  del payload) y `unlink` lo elimina; el VFS sigue el enlace o lo conserva con
  `nofollow`. `symlinkat(2)`/`readlinkat(2)` sobre `/dev` dejan de devolver
  `ENOSYS`.
- F3.3-b y F3.3-c: cliente 9P2000.L read-write (`NinePFs`, `NinePInode`, `Qid`,
  `NinePChannel`), dividido en `ninep.rs`, `ninep/proto.rs`, `ninep/inode.rs` y
  `ninep/tests.rs`. El transporte virtio-9p legacy vive en `kernel`; este crate
  aporta el protocolo, los fids y el análisis de mensajes. Cubre create, mkdir,
  mknod (solo REG/FIFO), unlink/rmdir, symlink/readlink, hard links, rename
  (`Trenameat` con `EXDEV` por `fs_id`), write, truncate, `set_mode`/`set_owner`/
  `set_times` y `Tfsync` en `NinePFs::sync`; los xattrs siguen en
  `NotSupported`. `cache_id` es `None`, `filesystem_id` es el `fs_id` del
  cliente y `msize` máximo 8192.
- procfs: árbol de solo lectura salvo ficheros de control con backend dinámico
  opcional (`ProcBackend`) y fallback estático; expone `uptime`, `meminfo`,
  `mounts`, `/proc/<pid>`, `/proc/self`, `/proc/<pid>/fd`,
  `/proc/<pid>/fdinfo/<fd>` (contenido `pos:`, `flags:`, `mnt_id:`, `ino:` y
  `Pid:` para pidfds), `/proc/<pid>/ns/{mnt,uts}` visibles en `lookup`/`readdir`
  (enlaces mágicos `mnt:[id]`/`uts:[id]` que `kernel` resuelve en la resolución
  de paths y en `access`), `oom_score`/`oom_score_adj`, `loginuid` (escritura y
  truncate), `uid_map` y `limits`; `/proc/<pid>/status` publica los cinco
  conjuntos de capabilities (`CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb`) y
  `/proc/sys/net/ipv4/ping_group_range` (0644) valida y actualiza el rango de
  grupos para ping `SOCK_DGRAM`; sin backend mantiene el contenido fijo
  anterior. `/proc/version` usa `kernel_abi::identity::VERSION_LINE` y
  `/proc/sys/kernel/{ostype,osrelease,version}` usan `SYSNAME`, `OS_RELEASE` y
  `VERSION_SYSCTL` (`0.1.0-kavrion`). `MountPoint::id` da identidad estable a
  cada montaje para `statx` y `fdinfo`.
- devtmpfs: árbol estático de once nodos de carácter, entre ellos `tty0` como
  alias de consola (`major` 4, `minor` 0), más los dispositivos de bloque
  y los nodos de carácter dinámicos de sus registros globales. No hay hotplug
  ni `uevent`, pero registrar o retirar un bloque o un carácter cambia
  `lookup`/`readdir` de inmediato; los nodos fijos se reconstruyen en cada
  `mount` y los dinámicos se resuelven contra el registro vivo. Los nombres de
  carácter admiten hasta cuatro componentes (`dri/card0`) y los intermedios se
  crean/retiran con el último hijo. `random`/`urandom` usan xorshift64* (no son
  CSPRNG); `console`/`tty` dependen de callbacks instalados por el kernel y
  devuelven `ENXIO` si faltan. `full` responde `ENOSPC` en escritura. Los nodos
  de bloque no tienen major/minor reales y solo permiten lectura. Los nodos
  fijos, dinámicos, de bloque y directorios guardan `mode`/`uid`/`gid` en un
  `DeviceMeta` atómico e implementan `set_mode`/`set_owner` (los bits de tipo
  se conservan y la metadata de caracteres se limpia al retirar el nodo), lo
  que desbloquea `fchown`/`fchmod` de `agetty`/`login` sobre `/dev/ttyS0`.
- ext4: recorrido y mutación reales mediante `libs/ext4-ro`; `Ext4Fs::new`
  valida superbloque/descriptores y expone raíz (`ino` 2), `lookup`,
  `readdir`, `read`, `write`, creación de ficheros/directorios/symlinks,
  hardlinks, rename, unlink/rmdir y truncate. Montado por el kernel en `/mnt`
  (ver `kernel`); el arranque usa `RDONLY` y el RW se pide explícitamente.
  El adaptador (`ext4_fs.rs`, `ext4_fs/device.rs`, `ext4_fs/inode.rs`) tiene
  caché de bloques por montaje (`ext4_fs/block_cache.rs`, LRU de 512
  entradas de 4 KiB, read-ahead de 32 KiB, bypass >= 64 KiB, invalidación por `write_blocks`),
  caché de inodos (`ext4_fs/inode_cache.rs`: la tabla guarda `Weak<InodeSlot>`,
  los slots los poseen los handles vivos y la caché de directorios, `release`
  retira la entrada débil al soltar el último handle y `InodeSlot::ino()` expone
  el número on-disk) y caché de directorios por montaje
  (`ext4_fs/dir_cache.rs`, 16384 entradas con LRU, `BTreeMap<String,
  Arc<InodeSlot>>` por inodo de directorio, `DirLookup::Hit`/`Absent`,
  invalidación en create/mkdir/unlink/rmdir/symlink/hard_link/rename).
  `MountContext` comparte estado, overrides, inodos, directorios, `fs_id` y
  `writable`; `lookup` consulta/llena la `DirCache` y refresca el `InodeSlot`;
  `readdir_cached` guarda además un snapshot inmutable `Arc<Vec<DirEntry>>`
  junto a la tabla `Pending` y lo construye con
  `Ext4::for_each_entry_in(ino, visit)` (streaming por bloques con nombre
  prestado, sin `Vec<u8>` por entrada); `write`/`truncate` actualizan el slot y
  cualquier mutación de namespace invalida el snapshot. Medido en VM:
  `os.stat /usr/bin/ls` 1.004 ms -> 0.068 ms y `scandir+stat` de `/usr/bin`
  1365.6 ms -> 186.7 ms. Las lecturas
  regulares por descriptor pasan por el page cache read-through de `kernel`
  (invalidado con `notify_modified`).
  Los metadatos mutables (`set_mode`/`set_owner`/`set_times`, además de los
  getters `uid`/`gid`/`atime`/`mtime`/`ctime`) se guardan en una tabla
  compartida en memoria por montaje (`ext4_fs/meta.rs`), clave por inodo: los
  overrides sobreviven a nuevos `lookup`/`stat` del mismo inodo y desaparecen al
  crear otro `Ext4Fs`; `set_mode` conserva `S_IFMT` y los setters devuelven
  `EROFS` si el dispositivo no es escribible. Los cambios no se persisten en
  disco (el rootfs Arch del laboratorio es RW pero el driver subyacente
  `ext4-ro` no tiene mutación de metadata de inodo) y la coherencia con
  `ext4-ro` queda pendiente. Sin journal/replay, htree ni xattrs; tiene caché
  de directorios por montaje pero el VFS no tiene dentry cache global; un solo
  dispositivo por montaje. `flush` es no-op en el driver legacy. El
  overlay es un driver aparte (`overlay.rs` y sus módulos) que compone dos
  árboles ya resueltos, no una capa de ext4.
- btrfs: superbloque y sonda; árboles chunk/root/extent pendientes. El btrfs
  real y LUKS quedan fuera del MVP.
- overlay: funcional read/write sobre dos `InodeRef` (lower RO + upper RW) con
  whiteouts `.wh.<name>` y copy-up de ficheros; crea los directorios upper que
  falten al modificar un subárbol lower y copia modo, owner, `atime`/`mtime` y
  xattrs. Implementa
  `symlink`, `hard_link`, `take_child`/`put_child` (rename de ficheros) y
  `set_mode`/`set_owner`/`set_times`; el rename de directorios devuelve `EXDEV`
  y los alias lower no copiados no se unifican. Sin ACLs, opaque dirs,
  redirect_dir ni workdir real. La implementación se reparte entre
  `overlay.rs`, `overlay/copy.rs`, `overlay/links.rs` y `overlay/xattr.rs`. El
  prefijo `.wh.` queda reservado en upper.
- sysfs: árbol sintético con `/sys/class/{tty,block,net,input,tpm,drm}/<device>`
  como symlinks relativos a `/sys/devices/virtual/<class>/<device>` y el mapa
  inverso `/sys/dev/{char,block}/MAJ:MIN`. Cada dispositivo publica `dev`,
  `uevent` y `subsystem` (más `size`/`ifindex`/`type`/`address` según la clase);
  `tpm0` añade `tpm_version_major=2` y `dev=10:224`; `card0`/`renderD128`
  publican un directorio padre virtio `device/` (`subsystem` a
  `/sys/bus/virtio`, `uevent` `PCI_SLOT_NAME=0000:00:01.0` y atributos PCI
  `0x1af4`/`0x1050`/revisión `0x01`) para libdrm; `size` de bloque queda
  visible también a través del symlink de clase. `uevent` es `0644`: valida
  acciones/UUID/argumentos, acepta `truncate` y llama al hook
  `set_uevent_hook` con `Uevent { action, devpath, subsystem, devname, major,
  minor, uuid }`; el resto de mutaciones devuelve `EROFS`. El inventario de
  block sale de devfs; `lo`/`eth0` y `event0..eventN` salen de los hooks
  `set_net_devices_hook` y `set_input_devices_hook` con fallback de laboratorio
  (interfaces con `ifindex`/`iflink`/`type`/`addr_len`/`addr_assign_type`/
  `dev_id`/`flags`/`mtu`/`address`/`operstate`/`carrier`/`speed`, y evdev
  `event0..event7` con `name`/`phys`/`uniq`/`properties`, `id/*` y
  `capabilities/{ev,key,rel,abs,msc,sw,led,snd}`). La clase `tty` cubre los
  cinco nodos del replay (`console`, `ptmx`, `tty`, `tty1`, `ttyS0`), con
  DEVPATH canónico `/devices/virtual/tty/<name>`. La clase `net` publica
  `/sys/class/net/lo` y `/sys/class/net/eth0`; su `uevent` emite
  `INTERFACE=<nombre>\nIFINDEX=<n>\n` y el snapshot
  `NETLINK_KOBJECT_UEVENT` incluye `lo` y `eth0` con `INTERFACE` e `IFINDEX`.
  `/sys/dev` y los symlinks de clase usan destinos relativos; `ttyS0` virtual
  no publica `device` ni `driver`, como en Linux. El kernel registra el hook en
  `kernel/src/net/uevent.rs`, soporta grupo netlink 2/unicast/`SCM_CREDENTIALS`,
  monta `/sys` RW y publica
  `STATX_ATTR_MOUNT_ROOT`; `/dev/tpm0` se registra solo tras un probe correcto
  con `DevFs::register_tpm_device`. El `/proc/self/mountinfo` del kernel usa el
  mismo `MountPoint::id()` que `statx`.
- cgroup2: árbol en memoria con `mkdir`/`rmdir`, `cgroup.procs`/`threads`
  validados contra la tabla de procesos, migración entre nodos y filtrado de
  PIDs muertos/zombis; owner/modo por nodo y atributo con delegación de systemd,
  hook `PidCgroupHook` para `/proc/<pid>/cgroup`, `subtree_control` estilo
  systemd y `O_TRUNC` aceptado como en kernfs. Expone
  `memory.current/max/high/low/min/peak`, `memory.swap.current/max`,
  `memory.stat`, `memory.events`, `memory.oom.group`, `pids.current/max`,
  `pids.events` y `pids.peak`; los límites se guardan por nodo con `max`
  (=`u64::MAX`), las escrituras aceptan `max` o dígitos y los archivos de solo
  lectura devuelven `EROFS`. No hay controladores reales (current/stat/events
  son constantes y los límites no se aplican). Los PIDs escritos en
  `cgroup.procs` se deduplican/migran por nodo y alimentan `pids.current`,
  `pids.peak` y `cgroup.events:populated` (recursivo en nodos no raíz; la raíz
  conserva `2`); las lecturas filtran los PIDs que el hook da por muertos.
- El page cache y sus pins viven en `kernel`; este crate solo expone
  `cache_id`, `cache_sharable` y `shared_writable`. El VFS no tiene dentry
  cache global (ext4 mantiene su `DirCache` por montaje);
  `openat2` vive en `kernel` y acepta los `RESOLVE_*` conocidos (máscara
  `0x3f`, rechaza `BENEATH` e `IN_ROOT` simultáneos, contención best-effort), y
  `fsopen` admite `tmpfs`, `proc` y `sysfs`; el path walk sí resuelve symlinks (`MAX_SYMLINKS` = 40) y tiene
  variantes `nofollow`; los permisos POSIX DAC están en `kernel-fs`
  (`Credentials`/`AccessMode`/`InodeMeta`, variantes `*_as`) y `kernel` ya los
  cablea en `vfs/permissions.rs`; `kernel` aplica el `umask` del proceso a
  `open(O_CREAT)`/`creat`, `mkdir`/`mkdirat` y `mknod`/`mknodat` (además del
  inodo de socket `AF_UNIX` en `vfs/mutate.rs`).
  Los xattrs existen en tmpfs y overlay (el overlay depende del backing);
  `dirfd`, `flock` y la validación de locks POSIX se implementan en `kernel`
  sobre este contrato. `readlink` lo compone el kernel leyendo el payload del
  inodo. tmpfs comparte páginas en mapeos `MAP_SHARED` vía
  `shared_writable = true` (con writeback al inodo y límites de coherencia
  descritos en `kernel`), pero conserva `cache_sharable = false`.
  9p tampoco comparte: `NinePInode` devuelve `cache_id = None` y
  `cache_sharable = false`, así que cada lectura/escritura vuelve al share; cada
  operación abre un fid temporal y los wrappers anteriores a un rename quedan
  obsoletos.

## Pendientes del workspace

Los pendientes del workspace están en [`05-roadmap.md`](05-roadmap.md): la
identidad Kavrion (`kernel-abi::identity`, `SYSNAME=Linux`, release
`0.1.0-kavrion`) y el tiempo de arranque (caché de directorios de ext4; VM de
~41 s a ~28 s de pared) quedaron cerrados el 2026-12-17. El pendiente
obligatorio restante es la instalación completa de `xinstall`, en curso en
`kernel-packaging` (core+autoinstalación con validación post-instalación
superada). Límites conocidos: ping/ICMP sin sockets `SOCK_DGRAM`/`SOCK_RAW`, DNS
externo no verificable, LUKS/btrfs fuera del MVP, Warning/taint old-kernel de
systemd por versión numérica `0.1.0` y limitaciones de polkit/ACL de journal.

## Extensiones de escritorio (2026-12-19)

- procfs: ficheros de tarea/comm, statm/smaps/environ/auxv/io/sched/mem,
  `/proc/net` con hook de backend, `/proc/stat`, `/proc/cpuinfo`, sysctl
  ampliado y comprobación de acceso por PID; tests en
  `procfs/desktop_tests.rs`.
- sysfs: conectores DRM/EDID, VT activo, CPU/firmware/module/bus PCI-USB y
  clases de hardware/energía, 32 nodos de entrada y `capabilities/ff`; tests
  en `sysfs/desktop_tests.rs`.
