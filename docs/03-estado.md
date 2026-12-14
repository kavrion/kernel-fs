# Estado

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md).

- VFS, normalización de paths, montajes, tmpfs, `CpioFs`, identidad de caché y
  política `cache_sharable`: implementados; la suite de host suma 243 tests.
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
- F3.3-b y F3.3-c: cliente 9P2000.L read-write (`NinePFs`, `NinePInode`, `Qid`,
  `NinePChannel`), dividido en `ninep.rs`, `ninep/proto.rs`, `ninep/inode.rs` y
  `ninep/tests.rs`. El transporte virtio-9p legacy vive en `kernel`; este crate
  aporta el protocolo, los fids y el análisis de mensajes. Cubre create, mkdir,
  mknod (solo REG/FIFO), unlink/rmdir, symlink/readlink, hard links, rename
  (`Trenameat` con `EXDEV` por `fs_id`), write, truncate, `set_mode`/`set_owner`/
  `set_times` y `Tfsync` en `NinePFs::sync`; los xattrs siguen en
  `NotSupported`. `cache_id` es `None`, `filesystem_id` es el `fs_id` del
  cliente y `msize` máximo 8192.
- procfs: árbol read-only con backend dinámico opcional (`ProcBackend`) y
  fallback estático; expone `uptime`, `meminfo`, `mounts`, `/proc/<pid>`,
  `/proc/self`, `/proc/<pid>/fd` y `/proc/<pid>/fdinfo/<fd>` (contenido
  `pos:`, `flags:`, `mnt_id:`, `ino:` y `Pid:` para pidfds), y sin backend
  mantiene el contenido fijo anterior. `MountPoint::id` da identidad estable
  a cada montaje para `statx` y `fdinfo`.
- devtmpfs: árbol estático de nodos de carácter más los dispositivos de bloque
  y los nodos de carácter dinámicos de sus registros globales. No hay hotplug
  ni `uevent`, pero registrar o retirar un bloque o un carácter cambia
  `lookup`/`readdir` de inmediato; los nodos fijos se reconstruyen en cada
  `mount` y los dinámicos se resuelven contra el registro vivo. Los nombres de
  carácter admiten hasta cuatro componentes (`dri/card0`) y los intermedios se
  crean/retiran con el último hijo. `random`/`urandom` usan xorshift64* (no son
  CSPRNG); `console`/`tty` dependen de callbacks instalados por el kernel y
  devuelven `ENXIO` si faltan. `full` responde `ENOSPC` en escritura. Los nodos
  de bloque no tienen major/minor reales y solo permiten lectura.
- ext4: recorrido y mutación reales mediante `libs/ext4-ro`; `Ext4Fs::new`
  valida superbloque/descriptores y expone raíz (`ino` 2), `lookup`,
  `readdir`, `read`, `write`, creación de ficheros/directorios/symlinks,
  hardlinks, rename, unlink/rmdir y truncate. Montado por el kernel en `/mnt`
  (ver `kernel`); el arranque usa `RDONLY` y el RW se pide explícitamente.
  Sin journal/replay, htree, xattrs ni page cache; un solo dispositivo por
  montaje. `flush` es no-op en el driver legacy. El overlay es un driver
  aparte (`overlay.rs` y sus módulos) que compone dos árboles ya resueltos, no
  una capa de ext4.
- btrfs: superbloque y sonda; árboles chunk/root/extent pendientes.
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
- sysfs: árbol de solo lectura con `/sys/class/{tty,block,net,input}`,
  `/sys/devices/virtual/...` y el mapa inverso `/sys/dev/{char,block}/MAJ:MIN`
  (enlace relativo al directorio canónico); cada nodo publica `dev`, `uevent` y
  `subsystem` (más `size`/`ifindex`/`type`/`address` según la clase). El
  inventario de block sale de devfs y `eth0`/`event0` son fijos de laboratorio.
  `/sys/dev/char/4:64` existe para que libudev resuelva `/dev/ttyS0` y
  `udevadm info`; la causa del `dev-ttyS0.device` unsupported y el cambio de
  montaje necesario están en `tecnica/02-filesystems.md` §9.
- cgroup2: árbol en memoria con `mkdir`/`rmdir`, `cgroup.procs`/`threads`
  validados contra la tabla de procesos y `subtree_control` estilo systemd;
  `chmod`/`chown`/`utimensat` y `O_TRUNC` se aceptan como en kernfs. Expone
  `memory.current/max/high/low/min/peak`, `memory.swap.current/max`,
  `memory.stat`, `memory.events`, `memory.oom.group`, `pids.current/max`,
  `pids.events` y `pids.peak`; los límites se guardan por nodo con `max`
  (=`u64::MAX`), las escrituras aceptan `max` o dígitos y los archivos de solo
  lectura devuelven `EROFS`. No hay controladores reales (current/stat/events
  son constantes y los límites no se aplican). Los PIDs escritos en
  `cgroup.procs` se deduplican por nodo y alimentan `pids.current`, `pids.peak`
  y `cgroup.events:populated` (recursivo en nodos no raíz; la raíz conserva
  `2`); no hay notificación de salida y las entradas viven hasta el `rmdir`.
- El page cache y sus pins viven en `kernel`; este crate solo expone
  `cache_id` y `cache_sharable`. Sin dentry cache ni resolución de symlinks en
  el path walk (`MAX_SYMLINKS` reservado) y sin permisos por proceso todavía.
  Los xattrs existen en tmpfs y overlay (el overlay depende del backing);
  `dirfd`, `flock` y los locks POSIX se implementan en `kernel` sobre este
  contrato. `readlink` lo compone el kernel leyendo el payload del inodo. tmpfs
  aún no comparte páginas: invalidar un pin exigiría desmapear las VMAs que lo
  usan. 9p tampoco comparte: `NinePInode` devuelve `cache_id = None` y
  `cache_sharable = false`, así que cada lectura/escritura vuelve al share; cada
  operación abre un fid temporal y los wrappers anteriores a un rename quedan
  obsoletos.
