# Interfaz pública

Detalle canónico: [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) y
[`tecnica/02-filesystems.md`](tecnica/02-filesystems.md).

- `vfs`: traits `Inode`, `File`, `FileSystem` y `Mount`; `InodeFile`; `Vfs`
  sobre `MountNamespace` (montajes, `resolve*`, `open_as`, `create_as`,
  `mkdir_as`, `unlink_as`, `rmdir_as`, `parent_as`, `mount_snapshot` y
  `mount_snapshot_absolute` para paths canónicos,
  `mount_fs`, `umount`, `set_propagation`, `set_mount_attrs`, `open_tree`,
  `clone_mount_tree`, `attach_mount_tree`), variantes `walk_mount_as`/
  `walk_mount_nofollow_as`, permisos POSIX DAC (`Credentials`, `AccessMode`,
  `InodeMeta`, `check_access`/`check_open`/`check_create`/`check_write`/
  `check_delete`/`check_sticky_delete`/`check_rename`), `DirEntry`, `FileType`,
  `StatFs` y constantes `S_IF*`. `Inode` expone getters `uid`/`gid`/`nlink`/`atime`/
  `mtime`/`ctime`, operaciones `mknod`, `symlink`, `hard_link`, `take_child`,
  `put_child`, `set_parent`, `rename` (default take/put; 9p usa `Trenameat`),
  `materialize_upper`, `add_link`, `drop_link`, `set_mode`, `set_owner` y
  `set_times`, identidad `cache_id`/`cache_sharable`/`shared_writable`/
  `filesystem_id`/`relative_path`, `readdir_cached` (snapshot compartido
  `Arc<Vec<DirEntry>>`, por defecto envuelve `readdir`) y xattrs
  `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr`, todos con defaults
  seguros para drivers read-only (`NotSupported` o `EOPNOTSUPP`).
- `path`: `normalize`, `resolve_at`, `split_parent`, `validate_name`, `is_normalized_absolute` y límites
  (`MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`).
- `mount`: `MountFlags` (`RDONLY`, `NOEXEC`, `NOSUID`, ...), `MountPoint`
  (`id` monotónico nunca 0, `bind_at`, `moved_to`, `set_flags`, `covers`),
  `covering_mount`/`mount_id_for_path`, `MountNamespace` clonable
  (`unshare`, tabla plana, `mount_fs(_with_data)`, `bind_mount` con `MS_REC`,
  `remount`, `move_mount`, `umount`, `umount_detach`, `set_mount_attrs`,
  `set_propagation` validado no-op, `open_tree`, `clone_mount_tree`,
  `attach_mount_tree`), `MountNamespaceRegistry`/`MountPropagation`/
  `initial_namespace`/`install_initial_namespace`/`set_initial_namespace`/
  `unshare_mount_namespace`, `MountAttrUpdate`/`validate_mount_attrs`/
  `flags_from_mount_attrs`/`apply_mount_attr_update` y
  `DetachedMountTree`/`OpenTree`. El kernel usa `MountPoint::id` para
  `STATX_MNT_ID`/`STATX_MNT_ID_UNIQUE` y `fdinfo`.
- `tmpfs`: `Tmpfs` funcional en RAM con directorios, ficheros, symlinks y FIFOs;
  lectura, escritura, truncado, `lookup`, `readdir`, `unlink`, `rmdir`,
  `mknod` (`S_IFREG`, `S_IFIFO`, `S_IFCHR`, `S_IFBLK` y `S_IFSOCK`; guarda
  `dev` para char/block y emula `null`/`zero`/`full`/`random`/`urandom`; tipo
  0, directorio o symlink `EINVAL`),
  `readdir_cached` con snapshot compartido invalidado por mutaciones de
  namespace, `symlink`/`readlink`, hard links con `nlink`, `take_child`/`put_child` para
  rename, metadatos mutables (`chmod`, `chown`, `set_times`) y xattrs
  `user.*` (nombre <= 255 bytes, valor/lista <= 64 KiB, presupuesto de 64 KiB
  por inodo y flags `CREATE`/`REPLACE`). Opciones de montaje con
  `TmpfsMountOptions`/`parse_mount_options`/`parse_octal_mode`/`parse_size`:
  `mode=` octal (≤ `0o7777`) y `size=` con sufijos binarios `K`/`M`/`G`
  (case-insensitive), opciones desconocidas ignoradas y duplicados con el último
  valor; `with_options`/`with_mount_data`/`apply_mount_options`/
  `apply_mount_data`/`mount_with_data` las aplican. La contabilidad
  `used_bytes()`/`size_limit()` cuenta solo bytes vivos de ficheros regulares,
  devuelve `ENOSPC` al superar `size=` y comprueba `EFBIG` del tope por fichero
  antes del cargo.
- `cpio_fs`: `CpioFs` read-only sobre una lista de `CpioEntrySpec` ya parseadas
  del initramfs; indexa un prefijo (`usr`, `lib`, `lib64`) y expone inodos con
  `lookup`/`readdir`/`read` sin copiar los datos.
- Identidad de caché: `Inode::cache_id() -> Option<(u64, u64)>`,
  `Inode::cache_sharable() -> bool` y `Inode::shared_writable() -> bool`
  (ambos `false` por defecto), `next_fs_id` y
  `set_modify_hook`/`notify_modified` para invalidar el page cache de tmpfs.
  `Inode::filesystem_id()` identifica el montaje sin caché (9p lo expone) y
  `Inode::relative_path()` permite a los drivers nativos resolver el destino de
  `rename`/`hard_link`. `cache_sharable` es `true` en `CpioInode` y `Ext4Inode`
  RO (compartición de solo lectura). `shared_writable` es `true` solo en tmpfs:
  los mapeos `MAP_SHARED` comparten páginas del page cache y el kernel escribe
  de vuelta al inodo al desmapear/`msync`; el resto de drivers conserva copias
  privadas o rechaza `MAP_SHARED|PROT_WRITE` con `EINVAL`.
- `block`: trait `BlockDevice` (`block_size`, `read_blocks` y, opcional,
  `write_blocks`/`is_writable`/`flush`) para dispositivos de bloques
  síncronos; `BLOCK_SIZE = 512` y `PartitionDevice` (vista de una partición,
  con escritura reenviada si el dispositivo la soporta).
- `partition`: parser MBR/GPT (`read_partitions`, `read_partitions_with_capacity`),
  CRC32 IEEE, protective MBR y `Partition { index, start_lba, sectors, kind }`.
- `ext4`: estructuras on-disk (`Ext4Superblock`, `Ext4Inode`,
  `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`) y sonda `probe`/
  `mount_ro` (valida magic y devuelve `NotSupported`).
- `ext4_fs`: `Ext4Fs` (monta `ext4_ro::Ext4` sobre un `Arc<dyn BlockDevice>`)
  y `Ext4Device` (adaptador al trait de `ext4-ro`, incluido
  `WritableBlockDevice`). Expone la raíz como `InodeRef`, `lookup`/`readdir`/
  `read` y, si el bloque es escribible, `write/create/mkdir/unlink/rmdir/
  rename/symlink/link/truncate/mknod` y xattrs persistentes. Los metadatos
  (`set_mode`/`set_owner`/`set_times`) se persisten en disco mediante
  `ext4-ro::Ext4::set_inode_*` y `set_xattr`; el `InodeSlot` compartido se
  actualiza con el inodo devuelto, de modo que sobreviven a remontajes y en RO
  los setters devuelven `EROFS`. `mknod` soporta REG/FIFO/char/block/socket y
  persiste `dev_t` en `i_block[0]`; los xattrs incluyen `trusted.*`,
  `security.capability` y ACLs `system.posix_acl_*` (ibody o bloque externo).
  Los nanosegundos no se persisten (segundos). `Ext4Device` incorpora una caché
  de bloques de 4 KiB por montaje (2 MiB, LRU, read-ahead de 32 KiB,
  lecturas/escrituras >= 64 KiB directas, escritura diferida en caché y volcado
  coalescido en `barrier`); cada `Ext4Inode` comparte un `InodeSlot` cacheado
  con su tamaño atómico, actualizado tras `write`/`truncate`, y la tabla de
  inodos guarda `Weak<InodeSlot>`; el montaje mantiene además una caché de
  directorios perezosa (`ext4_fs/dir_cache.rs`, LRU acotada a 16384 entradas,
  entradas `Ready`/`Pending` y parciales, snapshot de listado e invalidación en
  mutaciones) que `lookup` consulta y `readdir_cached` rellena con `readdir` en
  streaming sobre `Ext4::for_each_entry_in`; `getdents` del kernel empaqueta ese
  snapshot sin reconstruir el directorio. Las mutaciones usan las APIs por inodo
  de `ext4-ro` (`*_at`, `readlink_ino`, `for_each_entry_in`). El montaje de
  arranque sigue siendo RO; el RW es explícito y `ext4-ro` en RO corta las
  mutaciones con `EROFS`. Sin journal/replay (las imágenes sucias o con
  `INCOMPAT_RECOVER` se rechazan); los htree de profundidad 0 se convierten a
  lineales y los de profundidad mayor, igual que los xattrs `EA_INODE`, se
  rechazan con `NotSupported`; un solo dispositivo por montaje y el VFS no tiene
  dentry cache global.
- `vfat`: `VFatFs`/`VFatInode` sobre un `BlockDevice` de 512 bytes por sector:
  FAT12/FAT16/FAT32 read-write con parseo de BPB, LFN UTF-16LE, nombres cortos
  8.3, subdirectorios, create/unlink/rmdir/rename, cadenas de clusters, FAT
  espejo, FSInfo y flush; `statfs` recorre la FAT. Sin symlinks, hard links,
  nodos especiales, xattrs ni timestamps de nanosegundos; `set_owner` queda en
  memoria del handle y `set_mode` refleja `READ_ONLY` en disco; `cache_id` es
  `None` y `filesystem_id` es `fs_id`. Montable con `mount -t vfat`/`msdos`/`fat`.
- `devpts`: `DevPtsFs` expone la vista `/dev/pts` sobre la capa PTY nativa del
  kernel: raíz `0o755`, `ptmx` estático (`5:2`, `0o666`) y esclavos `N`
  (`136:N`, `0o620`) con `uid`/`gid`/modo mutables por número; `read`/`write`
  de los nodos sintéticos devuelven `ENXIO` y las mutaciones de namespace o
  `truncate` devuelven `EROFS` (salvo `set_mode`/`set_owner` de esclavos).
  `reset_slave_metadata` limpia la metadata al liberar el par PTY.
- `btrfs`: `BtrfsSuperblock`, `probe` y `mount_ro` (magic `_BHRfS_M` y
  `NotSupported`).
- `ninep`: `NinePFs`/`NinePInode` y `Qid`, un cliente 9P2000.L read-write
  sobre un `NinePChannel` inyectable, dividido en `ninep.rs` (fachada),
  `ninep/proto.rs` (mensajes, reader/writer y fids temporales) y
  `ninep/inode.rs`. Negocia `msize` hasta 8192, adjunta la raíz con `Tattach`
  y resuelve `Twalk`/`Tlopen`/`Tread`/`Treaddir`/`Tgetattr`/`Tclunk` además de
  `Tlcreate`, `Tsymlink`, `Tmknod`, `Treadlink`, `Tsetattr`, `Tfsync`, `Tlink`,
  `Tmkdir`, `Trenameat`, `Tunlinkat` y `Twrite` (troceado a `msize - 23`);
  `readdir` usa offsets y los errores `Rlerror` se mapean a errno. `NinePInode`
  implementa create/mkdir/mknod (REG/FIFO)/unlink/rmdir/symlink/hard_link/
  rename/write/truncate/set_mode/set_owner/set_times; los xattrs devuelven
  `NotSupported` y `cache_id` sigue siendo `None`.
- `procfs`: `ProcFs` con backend dinámico inyectable (`ProcBackend`):
  `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`, `mounts`,
  `/proc/<pid>/{stat,status,cmdline,maps,exe,fd,fdinfo,cgroup,loginuid,uid_map,limits}`,
  `/proc/sys/kernel/{hostname,domainname,ostype,osrelease,version,cap_last_cap,random/boot_id}`,
  `/proc/sys/fs/{file-max,nr_open}`,
  `/proc/sys/net/ipv4/ping_group_range`,
  `/proc/<pid>/ns/{mnt,uts}` y alias `/proc/self`; `cgroup_for(pid)` permite al
  backend real publicar `0::<ruta>` y `ping_group_range`/
  `set_ping_group_range` exponer el rango efectivo de sockets ping;
  `/proc/<pid>/status` incluye `CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb`
  desde `ProcProcess`; mantiene un árbol estático de fallback si no hay
  backend. Los enlaces mágicos `mnt:[id]`/`uts:[id]` de
  `ns/` los resuelve `kernel` en la resolución de paths y en `access`.
  `fdinfo/<fd>` usa `ProcBackend::fdinfo` y el snapshot `ProcFdInfo` (`pos`,
  `flags`, `mnt_id`, `ino` y `pid` opcional para pidfds); `loginuid` admite
  escritura/truncate validados, `uid_map` sirve el namespace inicial y `limits`
  la tabla de rlimits. El backend recorta el prefijo del root lógico al
  responder `readlink` de `exe`, de modo que seguir `/proc/self/exe` dentro de
  un `chroot` resuelve el ejecutable real.
- `char`: contrato mínimo y object-safe `CharDevice`
  (`read`/`write`/`ioctl`/`poll`/`mmap`/`open`/`is_tty`) y `DeviceMapping`
  (`len`, `page_physical`, `retain`, `release`) para memoria de dispositivo
  compartida con VMAs. El registro global acepta nombres anidados
  (`dri/card0`), crea y retira directorios intermedios y asigna inodos
  estables; los tokens de `register_device_mapping`/`retain_device_mapping`/
  `release_device_mapping` cuentan páginas por VMA y por copia de `fork`.
  También expone `CharDirEntry` para `readdir`. `Inode::char_device()` es el
  enlace entre devtmpfs y la capa de descriptores.
- `devfs`: `DevFs`, devtmpfs dividido en `devfs/{mod,nodes,block,links}.rs`:
  nodos de carácter fijos (`null`, `zero`, `full`, `random`, `urandom`,
  `console`, `tty`, `tty0`, `ttyS0`, `tty1`, `ptmx`; `tty0` es el alias de
  consola con major 4, minor 0) y los directorios `pts/` y `shm/`;
  `set_console_io` conecta la consola y `FileSystem::mount` construye ese árbol.
  Los dispositivos de bloque viven en un registro global independiente del
  montaje: `register_block_device`, `unregister_block_device`, `block_device`,
  `block_device_names` y `reset_block_devices` publican nodos `S_IFBLK | 0o660`
  en `/dev` con lectura alineada a 512 bytes, `EROFS` en escritura/truncado y
  `readdir` dinámico. Los nodos de carácter dinámicos (`register_char_device`,
  `unregister_char_device`, `char_device`, `char_device_names`,
  `reset_char_devices`) son `S_IFCHR | 0o600`, admiten nombres con `/` y
  aparecen/desaparecen en caliente en `lookup` y `readdir`. Los symlinks
  dinámicos (`Inode::symlink`, `size()` = target y `read` del payload, modo
  `S_IFLNK | 0o777`) se guardan en una tabla global con inodos propios; el VFS
  los sigue o los deja sin resolver con `nofollow` (`O_NOFOLLOW`/`readlink`) y
  `Inode::unlink` los elimina (`rmdir` de un symlink da `ENOTDIR`;
  `reset_symlinks()` limpia la tabla en tests). El registro rechaza colisiones
  simétricas entre fijos, bloque, caracteres y symlinks. Todos los nodos,
  symlinks y directorios exponen `uid`/`gid` y aceptan `set_mode`/`set_owner`
  con `DeviceMeta` atómico (`set_mode` conserva el tipo). La apertura real de
  `/dev/ptmx` y `/dev/pts/N` la intercepta `kernel` para crear pares PTY;
  `/dev/dri/card0` también la intercepta para crear el `DrmFile` por descriptor.
- `overlay`: `OverlayFs::new(lower, upper, work)` monta un overlay read/write
  sobre dos `InodeRef` de directorio; `lookup`/`read` leen upper y caen a lower,
  `create`/`mkdir`/`write`/`truncate` escriben en upper con copy-up, `unlink`/
  `rmdir` crean whiteouts `.wh.<name>`, y `readdir` fusiona ambas capas.
  `symlink`, `hard_link`, `take_child`/`put_child` (rename de ficheros),
  `set_mode`/`set_owner`/`set_times` y xattrs usan copy-up preservando datos,
  metadatos y xattrs del lower; `materialize_upper` expone el backing superior
  para los enlaces. El rename de directorios devuelve `EXDEV`, los alias lower
  que nunca se copiaron no se unifican y el workdir se valida pero no se usa.
  La implementación se divide en `overlay.rs`, `overlay/copy.rs`,
  `overlay/links.rs` y `overlay/xattr.rs`. `OverlayConfig` conserva el triple
  textual lower/upper/work para el futuro parser de datos de montaje.
- `cgroup2`: `Cgroup2Fs` monta la jerarquía unificada en memoria y
  `Cgroup2Mount`/`CgroupHandle` permiten conservar el árbol y sumar CPU
  (`add_cpu_usage`/`add_cpu_time`). Guarda owner/modo por directorio y atributo
  (delegación de systemd), migra PIDs entre nodos, filtra muertos/zombis y
  notifica migraciones con `set_pid_cgroup_hook` para `/proc/<pid>/cgroup`.
  Expone los atributos core
  (`cgroup.controllers`, `cgroup.subtree_control`, `cgroup.procs`,
  `cgroup.threads`, `cgroup.events`, `cgroup.type`, `cgroup.max.*`,
  `cgroup.stat`, `cgroup.kill`, `cgroup.freeze`, `cgroup.pressure`) y los de
  systemd: `memory.current/max/high/low/min/peak`, `memory.swap.current/max`,
  `memory.stat`, `memory.events`, `memory.oom.group`, `pids.current/max`,
  `pids.events`, `pids.peak`, `cpu.stat`, `cpu.max` y `cpu.weight`. Los
  límites se guardan por nodo con `u64::MAX` para `max` y no se aplican; las
  escrituras aceptan `max`/dígitos o rangos validados (`EINVAL` en otro caso) y
  los atributos de solo lectura devuelven `EROFS`. `set_process_hooks`
  conecta la validación de PIDs; `set_event_hook`/`clear_event_hook` notifican
  `CgroupEvent { path, ino, kind: Populated|Frozen|Removed }` fuera del lock
  del árbol; `set_cpu_stat_hook`/`clear_cpu_stat_hook` permiten un
  `CpuTimes` en vivo para `cpu.stat`; `CONTROLLERS` es la lista publicada por
  `cgroup.controllers`.
- `sysfs`: `SysFs` monta un árbol sintético con
  `/sys/class/{tty,block,net,input,tpm,drm}/<device>` como symlinks relativos
  a `/sys/devices/virtual/<class>/<device>`, `/sys/dev/{char,block}/MAJ:MIN`,
  `/sys/fs/cgroup`, `/sys/bus/virtio` y los atributos
  `dev`/`uevent`/`subsystem` (más `size`/`ifindex`/`type`/`address` según la
  clase y `tpm_version_major` en `tpm`). La clase `drm` publica `card0` y
  `renderD128` con un padre virtio `device/` (`subsystem` relativo a
  `/sys/bus/virtio`, `uevent` con `PCI_SLOT_NAME=0000:00:01.0` y
  `vendor`/`device`/`revision`/`subsystem_vendor`/`subsystem_device`) para
  libdrm. La clase `net` obtiene las interfaces del hook
  `NetDevicesHook`/`set_net_devices_hook` (fallback de laboratorio `lo`/`eth0`)
  y publica `uevent`, `subsystem`, `ifindex`, `iflink`, `type`, `addr_len`,
  `addr_assign_type`, `dev_id`, `flags`, `mtu`, `address`, `operstate`,
  `carrier` y `speed` cuando existe; su `uevent` emite
  `INTERFACE=<nombre>\nIFINDEX=<n>\n`. La clase `input` obtiene hasta ocho
  nodos `event0..eventN` del hook `InputDevicesHook`/`set_input_devices_hook`
  (fallback de laboratorio `event0` teclado y `event1` puntero) con `dev`,
  `uevent`, `subsystem`, `name`, `phys`, `uniq`, `properties`,
  `capabilities/{ev,key,rel,abs,msc,sw,led,snd}` e
  `id/{bustype,vendor,product,version}`; major 13 y minor `64 + N`. La clase
  `tty` publica los cinco nodos del replay (`console`, `ptmx`, `tty`, `tty1`,
  `ttyS0`); la clase `tpm` publica `tpm0` (`dev=10:224`, `uevent`, `subsystem`,
  `tpm_version_major=2`). `uevent` es `0644` y acepta `add`, `remove`,
  `change`, `move`, `online`, `offline`, `bind` y `unbind`, con UUID y
  argumentos `KEY=VALUE` opcionales; `truncate` se acepta como en kernfs y el
  resto de atributos y el árbol devuelven `EROFS`.
  `set_uevent_hook`/`clear_uevent_hook`, `Uevent`, `UeventAction`,
  `UeventHook`, `InputDeviceInfo`, `InputAbsInfo`, `InputDevicesHook`,
  `set_input_devices_hook`, `clear_input_devices_hook`, `NetDeviceInfo`,
  `NetDevicesHook`, `set_net_devices_hook` y `clear_net_devices_hook` forman
  la API pública de hooks; los enlaces (`subsystem`, `/sys/dev/*`,
  `/sys/class/*`) se sirven con `readlink`.
