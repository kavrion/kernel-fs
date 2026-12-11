# kernel-fs — VFS y filesystems de kernel

## Propósito

`kernel-fs` implementa la capa de ficheros del kernel: objetos del VFS,
resolución de paths, tabla de montajes y drivers de filesystem. Es la base real
y testeable sobre la que `kernel` monta `/`, `/dev`, `/proc`, `/mnt` y
`/overlay`, y la que integra ext4 RO/RW de `libs/ext4-ro`.

## Capa

Segunda capa de servicios. Depende de `kernel-abi` (tipos y errno),
`kernel-core` (`KernelError`/`KernelResult`, `SpinLock`) y de la librería local
`libs/ext4-ro` por path. No contiene `unsafe`.

## Interfaz pública

- `vfs`: traits `Inode`, `File`, `FileSystem` y `Mount`; `InodeFile`; `Vfs`
  (registro de montajes, `mount`, `mount_fs`, `umount`, `resolve`,
  `resolve_relative`, `mount_snapshot`, `open`, `create`, `mkdir`, `unlink`,
  `rmdir`, `parent`), `walk_mount`; `DirEntry`, `FileType`, `StatFs` y
  constantes `S_IF*`. `Inode` expone getters `uid`/`gid`/`nlink`/`atime`/
  `mtime`/`ctime`, operaciones `mknod`, `symlink`, `hard_link`, `take_child`,
  `put_child`, `set_parent`, `rename` (default take/put; 9p usa `Trenameat`),
  `materialize_upper`, `add_link`, `drop_link`, `set_mode`, `set_owner` y
  `set_times`, identidad `cache_id`/`cache_sharable`/`filesystem_id`/
  `relative_path`, y xattrs
  `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr`, todos con defaults
  seguros para drivers read-only (`NotSupported` o `EOPNOTSUPP`).
- `path`: `normalize`, `resolve_at`, `split_parent`, `validate_name` y límites
  (`MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`).
- `mount`: `MountFlags` (`RDONLY`, `NOEXEC`, `NOSUID`, ...) y `MountPoint`.
- `tmpfs`: `Tmpfs` funcional en RAM con directorios, ficheros, symlinks y FIFOs;
  lectura, escritura, truncado, `lookup`, `readdir`, `unlink`, `rmdir`,
  `mknod` (`S_IFREG` vacío y `S_IFIFO`; char/block/socket `EOPNOTSUPP`),
  `symlink`/`readlink`, hard links con `nlink`, `take_child`/`put_child` para
  rename, metadatos mutables (`chmod`, `chown`, `set_times`) y xattrs
  `user.*` (nombre <= 255 bytes, valor/lista <= 64 KiB, presupuesto de 64 KiB
  por inodo y flags `CREATE`/`REPLACE`).
- `cpio_fs`: `CpioFs` read-only sobre una lista de `CpioEntrySpec` ya parseadas
  del initramfs; indexa un prefijo (`usr`, `lib`, `lib64`) y expone inodos con
  `lookup`/`readdir`/`read` sin copiar los datos.
- Identidad de caché: `Inode::cache_id() -> Option<(u64, u64)>`,
  `Inode::cache_sharable() -> bool` (por defecto `false`), `next_fs_id` y
  `set_modify_hook`/`notify_modified` para invalidar el page cache de tmpfs.
  `Inode::filesystem_id()` identifica el montaje sin caché (9p lo expone) y
  `Inode::relative_path()` permite a los drivers nativos resolver el destino de
  `rename`/`hard_link`. Solo `CpioInode` y `Ext4Inode` devuelven `true`; tmpfs,
  overlay, devfs, procfs y 9p conservan copias privadas. La política es compartir
  únicamente inodos inmutables: tmpfs tendría que invalidar y desmapear pins de
  forma atómica y queda para más adelante.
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
  rename/symlink/link/truncate`. El montaje de arranque sigue siendo RO; el RW
  es explícito. Sin journal ni htree (ADR-0019).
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
- `procfs`: `ProcFs` read-only con backend dinámico inyectable (`ProcBackend`):
  `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`, `mounts`,
  `/proc/<pid>/{stat,status,cmdline,maps,exe,fd}`, alias `/proc/self`; mantiene
  un árbol estático de fallback si no hay backend.
- `char`: contrato mínimo y object-safe `CharDevice`
  (`read`/`write`/`ioctl`/`poll`/`mmap`/`open`/`is_tty`) y `DeviceMapping`
  (`len`, `page_physical`, `retain`, `release`) para memoria de dispositivo
  compartida con VMAs. El registro global acepta nombres anidados
  (`dri/card0`), crea y retira directorios intermedios y asigna inodos
  estables; los tokens de `register_device_mapping`/`retain_device_mapping`/
  `release_device_mapping` cuentan páginas por VMA y por copia de `fork`.
  También expone `CharDirEntry` para `readdir`. `Inode::char_device()` es el
  enlace entre devtmpfs y la capa de descriptores.
- `devfs`: `DevFs`, devtmpfs con nodos de carácter fijos (`null`, `zero`,
  `full`, `random`, `urandom`, `console`, `tty`, `ptmx`) y el directorio
  `pts/`; `set_console_io` conecta la consola y `FileSystem::mount` construye
  ese árbol. Los dispositivos de bloque viven en un registro global
  independiente del montaje: `register_block_device`, `unregister_block_device`,
  `block_device`, `block_device_names` y `reset_block_devices` publican nodos
  `S_IFBLK | 0o660` en `/dev` con lectura alineada a 512 bytes, `EROFS` en
  escritura/truncado y `readdir` dinámico. Los nodos de carácter dinámicos
  (`register_char_device`, `unregister_char_device`, `char_device`,
  `char_device_names`, `reset_char_devices`) son `S_IFCHR | 0o600`, admiten
  nombres con `/` y aparecen/desaparecen en caliente en `lookup` y `readdir`.
  La apertura real de `/dev/ptmx` y `/dev/pts/N` la intercepta `kernel` para
  crear pares PTY; `/dev/dri/card0` también la intercepta para crear el
  `DrmFile` por descriptor.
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
- `sysfs`: placeholder que devuelve `NotSupported`.

## Dependencias

```
kernel-fs -> kernel-abi, kernel-core, ext4-ro (path ../../libs/ext4-ro)
```

Sin crates externos. `no_std` + `alloc` cuando no se compila en tests.

## Estado

- VFS, normalización de paths, montajes, tmpfs, `CpioFs`, identidad de caché y
  política `cache_sharable`: implementados; la suite de host suma 163 tests.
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
  fallback estático; expone `uptime`, `meminfo`, `mounts`, `/proc/<pid>` y
  `/proc/self`, y sin backend mantiene el contenido fijo anterior.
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
- sysfs: placeholder que devuelve `NotSupported`.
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

## Cómo probar

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```

## Próximos pasos

1. Resolución de symlinks en el path walk (límite `MAX_SYMLINKS`), permisos
   POSIX y `mknod` de char/block/socket; los FIFOs, `dirfd`, xattrs, `flock`,
   `readlink` y la creación de enlaces ya están cubiertos entre este crate y
   `kernel`.
2. Permisos POSIX reales (`umask`, comprobación de uid/gid) y `setattr`
   completo; los campos ya se guardan y reportan en tmpfs.
3. Dentry cache y caché de inodos/extents para ext4; hoy cada lectura relee
   metadatos.
4. Compartición de páginas en tmpfs cuando exista invalidación atómica de pins;
   hoy solo los inodos inmutables son `cache_sharable`.
5. btrfs RO: chunk tree, root tree y resolución de subvolúmenes `@`/`@home`.
6. overlay: workdir transaccional, ACLs, opaque dirs, redirect_dir y rename de
   directorios; la unificación de alias lower no copiados también queda
   pendiente. Hoy cubre whiteouts, copy-up de datos/metadatos/xattrs, symlinks,
   hard links y rename de ficheros.
7. procfs dinámico (`uptime`, `meminfo`, `mounts`, `/proc/<pid>` reales) y
   sysfs conectado al modelo de dispositivos.
8. devtmpfs con hotplug real: eventos, registro de drivers y
   creación/eliminación de nodos en caliente; los nodos de bloque ya existen y
   son de solo lectura.
9. ext4 RW sin journal ya existe (ADR-0019); faltan journal/replay,
   consistencia ante power-cut y htree. 9p ya es read-write (F3.3-c), pero
   siguen faltando sus xattrs y `mknod` de char/block/socket.
10. Integración `xpm`/`xpm-aur` sobre la escritura real y, más adelante,
    virtio-fs como alternativa a 9p; la deuda de servidor TCP y red externa
    queda en `kernel-tests`.

## Documentación

- [`docs/README.md`](docs/README.md): portal, propósito, estado y por dónde
  empezar.
- [`docs/tecnica.md`](docs/tecnica.md): índice breve de los dominios técnicos.
- [`docs/tecnica/01-arquitectura-y-vfs.md`](docs/tecnica/01-arquitectura-y-vfs.md):
  arquitectura, caché, CpioFs, paths y montajes.
- [`docs/tecnica/02-filesystems.md`](docs/tecnica/02-filesystems.md): tmpfs,
  procfs, devtmpfs (incluido el registro de bloque), overlay, ext4, btrfs y 9p
  RW.
- [`docs/tecnica/03-errores-tests-limites.md`](docs/tecnica/03-errores-tests-limites.md):
  errores, tests, limitaciones y próximos pasos.
- [`docs/estructura.md`](docs/estructura.md): árbol de `src/`, responsabilidades,
  tests y límites.

## License

Doble licencia: GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Copyright (C) 2026 Kavrion - X - Xscriptor <x@xscriptor.com>. See `LICENSE`, `LICENSE-GPL-3.0` and `COMMERCIAL.md`.

## Workspace

Este repositorio forma parte del workspace del kernel Kavrion. Los crates entre
repos usan dependencias de path hermanas (`../kernel-*`); clona el workspace
completo para compilar.
