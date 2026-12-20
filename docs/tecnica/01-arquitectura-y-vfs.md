# kernel-fs — arquitectura y VFS

Volver al [índice](../tecnica.md).

## 1. Arquitectura

```text
kernel
   │
   ▼
  Vfs ── MountPoint ── MountFlags
   │        │
   │        └── root: Arc<dyn Inode>
   ▼
Arc<dyn Inode> ── InodeFile (offset + OpenFlags)
   │
   ├── Tmpfs
   ├── CpioFs (initramfs read-only por prefijo)
   ├── ProcFs (backend dinámico con fallback estático)
   ├── DevFs (devtmpfs con nodos char y registro de bloque)
   ├── DevPtsFs (vista /dev/pts sobre la capa PTY nativa)
   ├── Ext4Fs (ext4 RO/RW sobre BlockDevice; metadatos, xattrs y mknod persistentes)
   ├── VFatFs (FAT12/16/32 read-write con LFN UTF-16LE)
   ├── NinePFs (9P2000.L read-write sobre NinePChannel)
   ├── OverlayFs (lower RO + upper RW con whiteouts y copy-up)
   ├── Ext4 (probe)
   ├── Btrfs (probe)
   └── Sys (stub)
```

`Vfs` no conoce drivers concretos: solo recibe `MountPoint` con un
`Arc<dyn Inode>` raíz. `MountPoint` se construye a partir de un
`dyn FileSystem` mediante `Vfs::mount_fs`. Cada `MountPoint` recibe un `id`
monotónico (nunca 0 y nunca reutilizado) al construirse; `covering_mount`
elige el target más largo y `mount_id_for_path` expone esa identidad al
kernel para `statx` y `/proc/<pid>/fdinfo`.

## 2. Módulos

| Módulo | Contenido |
|---|---|
| `vfs` | `mod.rs` (re-exports), `node.rs` (traits `Inode`/tipos/caché), `file.rs` (`InodeFile`, `FileSystem`, `Mount`), `permissions.rs` (DAC POSIX, `Credentials`, `AccessMode`, `InodeMeta`), `walk.rs` (path walk con symlinks y `*_as`), `registry.rs` (`Vfs` sobre `MountNamespace`, variantes `*_as`) y `tests.rs` + `tests/{walk,permissions,mount_api}.rs` |
| `path` | Normalización léxica, join contra `cwd`, split y validación |
| `mount` | `mount.rs` (flags, `MountPoint`, id estable) + `attrs.rs` (`MOUNT_ATTR_*`, `MountAttrUpdate`), `namespace.rs` (`MountNamespace`, registro/initial/unshare, propagación no-op) y `tree.rs` (`DetachedMountTree`, `OpenTree`); `covering_mount`/`mount_id_for_path` |
| `block` | Trait `BlockDevice`, `BLOCK_SIZE` y `PartitionDevice` |
| `partition` | Parser MBR/GPT, CRC32, protective MBR y `Partition` |
| `tmpfs` | `mod.rs` (fachada y `FileSystem`), `node.rs` (almacén y contabilidad `TmpAccounting`), `inode.rs` (operaciones `Inode`), `options.rs` (`mode=`/`size=`) y tests |
| `cpio_fs` | Initramfs read-only indexado por prefijo (`CpioFs`, `CpioEntrySpec`) |
| `ext4` | Estructuras on-disk y `probe`/`mount_ro` |
| `ext4_fs` | Adaptador VFS de `ext4-ro`: `Ext4Fs`, `Ext4Device` con caché de bloques por montaje (write-back por barrera y coalescencia en `block_cache/`), `Ext4Inode` con `MountContext` compartido (estado, inodos, directorios, `fs_id`, `writable`), APIs `*_at` por inodo, caché de inodo con `Weak<InodeSlot>` (`inode_cache.rs`), caché de directorios perezosa LRU de 16384 entradas (`dir_cache.rs`) y helpers de metadatos persistentes (`meta.rs`: modo, tiempos, `dev_t`, errores xattr) |
| `vfat` | FAT12/FAT16/FAT32 read-write sobre `BlockDevice`: BPB, LFN UTF-16LE, subdirectorios, create/unlink/rmdir/rename, FAT espejo, FSInfo/flush y `statfs` (`vfat/{mod,dir,name,inode}.rs`) |
| `devpts` | Vista `/dev/pts` sobre la capa PTY nativa: `DevPtsFs`, `ptmx` 5:2, esclavos 136:N con metadata mutable y mutaciones EROFS (`devpts.rs`) |
| `ninep` | Cliente 9P2000.L read-write: `NinePFs`, `NinePInode`, `NinePChannel`, fids y mensajes (`ninep/proto.rs`, `ninep/inode.rs`) |
| `btrfs` | Superbloque, `probe`/`mount_ro` |
| `overlay` | Overlay read/write: merge, whiteouts, copy-up de datos/metadatos/xattrs, symlinks, hard links y rename de ficheros (`overlay/copy.rs`, `overlay/links.rs`, `overlay/xattr.rs`) |
| `procfs` | procfs con backend dinámico (`ProcBackend`), `fdinfo`, nodos de login (`loginuid`/`uid_map`/`limits`), `/proc/<pid>/ns/{mnt,uts}` (enlaces mágicos resueltos por `kernel`) y fallback estático |
| `sysfs` | Árbol sintético de dispositivos con symlinks de clase, `lo`/`eth0` en `net`, `/sys/dev`, atributos y `uevent` escribible con hook |
| `devfs` | devtmpfs con nodos de carácter (incluido `tty0` como alias de consola `4:0`), callbacks de consola, registro global de dispositivos de bloque (`S_IFBLK`), caracteres dinámicos y symlinks dinámicos (`devfs/mod.rs`, `devfs/nodes.rs`, `devfs/block.rs`, `devfs/links.rs`) |

### Permisos POSIX y `Vfs` con credenciales

`vfs/permissions.rs` implementa el DAC POSIX y los overrides de Linux:

- `Credentials { uid, gid, groups[32], group_count, capabilities }` usa los IDs
  de filesystem (`fsuid`/`fsgid`) y una máscara de capabilities; `Credentials::root()`
  (uid 0, todas las capabilities) conserva el comportamiento histórico de las
  APIs sin credenciales. `with_groups` rechaza más de 32 grupos con `EINVAL`.
- `InodeMeta { mode, uid, gid }` evalúa los bits owner/group/other, con
  owner si `uid` coincide, group si `gid` coincide o está en `groups`, y other
  en el resto. `AccessMode(R/W/X)`; `F_OK` siempre concede.
- Root (uid 0) o `CAP_DAC_OVERRIDE`/`CAP_DAC_READ_SEARCH` saltan lectura y
  escritura, pero ejecución/búsqueda exige al menos un bit `0o111` y la
  capability adecuada (directorio: `CAP_DAC_READ_SEARCH`; fichero:
  `CAP_DAC_OVERRIDE`). Un directorio sin bits de ejecución no se atraviesa ni
  como root.
- `check_open` traduce `O_RDONLY`/`O_WRONLY`/`O_RDWR` y añade `W` con
  `O_TRUNC`; `check_create` exige `W|X` en el directorio; `check_write`/
  `check_truncate` rechazan directorios con `EISDIR`; `check_delete` exige
  `W|X` y aplica el bit sticky (`S_ISVTX`: solo owner del victim, owner del
  directorio, root o `CAP_FOWNER`; si no `EPERM`); `check_rename` comprueba
  padre origen (`check_delete`) y destino (`check_create`).
- `Vfs` conserva las APIs sin credenciales con `Credentials::root()` y añade
  variantes `resolve_as`, `resolve_nofollow_as`, `resolve_relative_as`,
  `resolve_from_root_with_as`, `open_as`, `create_as`, `mkdir_as`,
  `unlink_as`, `rmdir_as`, `parent_as`, `check_access` y `may_access`; el
  walker (`walk_mount_as`, `walk_mount_nofollow_as`) valida el permiso `X` de
  cada directorio recorrido. `kernel` ya mapea las credenciales del proceso a
  `kernel_fs::vfs::Credentials` en `kernel/src/vfs/permissions.rs` y usa estas
  variantes en resolución y mutaciones; el `umask` sigue pendiente.

### Contrato de `Inode`

El trait `Inode` expone tres capas:

- **Lectura y recorrido**: `ino`, `mode`, `size`, `file_type`, `lookup`,
  `readdir`, `readdir_cached` (snapshot `Arc<Vec<DirEntry>>`; por defecto
  envuelve `readdir`), `read`, `cache_id`, `cache_sharable` y `shared_writable`.
- **Metadatos**: getters `uid`, `gid`, `nlink`, `atime`, `mtime` y `ctime`.
  Los defaults son `0/0/1/{0,0}`; el kernel compone `Metadata` con ellos.
  `tmpfs` los inicializa y actualiza con el reloj de pared de `kernel-core`
  (`realtime_epoch` + uptime) en creación, `write`, `truncate`, `set_times` y
  mutaciones de directorio/enlaces.
- **Mutaciones**: `create`, `mkdir`, `mknod`, `unlink`, `rmdir`, `write`,
  `truncate`, `symlink`, `hard_link`, `take_child`, `put_child`, `set_parent`,
  `materialize_upper`, `add_link`, `drop_link`, `set_mode`, `set_owner` y
  `set_times`. `set_parent` es no-op y `materialize_upper` devuelve
  `NotSupported` por defecto; el resto de operaciones también devuelve
  `NotSupported` si el driver no las implementa.
- **Xattrs**: `get_xattr`, `set_xattr`, `list_xattrs` y `remove_xattr`; el
  default de las cuatro es `EOPNOTSUPP` y un atributo ausente en un driver que
  sí los soporta devuelve `ENODATA`.

`tmpfs` implementa las mutaciones (incluido `mknod` de REG/FIFO/char/block/
socket con `dev_t`), los getters y los xattrs (`user.*`); `cpio` conserva los
defaults read-only; `ext4` implementa getters sobre el `InodeSlot` cacheado
(refrescado en `lookup` y tras mutaciones) y persiste `set_mode`/`set_owner`/
`set_times`, `mknod` y xattrs con `ext4-ro::Ext4::set_inode_*`/`set_xattr`
(`set_mode` conserva `S_IFMT`, `set_times` trata `None` como `UTIME_OMIT`, los
setters devuelven `EROFS` si el bloque no es escribible o el montaje es RO, y
los htree de profundidad 0 se convierten a lineales mientras los de mayor
profundidad se rechazan); `vfat` implementa mutaciones FAT12/16/32 y
`statfs`; `devpts` solo permite metadata mutable de esclavos y devuelve `EROFS`
en el resto; `overlay` implementa los getters,
`materialize_upper`, `symlink`, `hard_link`, `take_child`/`put_child` y
`set_mode`/`set_owner`/`set_times`/xattrs con copy-up, pero el rename de
directorios devuelve `EXDEV`. El kernel
traduce `NotSupported` a `ENOSYS` y corta antes con `EROFS` cuando la ruta cae
en un montaje `RDONLY`. `NinePInode` implementa `lookup`, `readdir`, `read`,
`create`, `mkdir`, `mknod` (REG/FIFO), `unlink`, `rmdir`, `symlink`/`readlink`,
`hard_link`, `rename`, `write`, `truncate` y `set_mode`/`set_owner`/`set_times`;
los xattrs devuelven `NotSupported`.

`Inode::rename` es la operación que usa el kernel: el default compone
`take_child`/`put_child`/`set_parent` y los drivers con transacción nativa la
sobrescriben (9p usa `Trenameat`). Es responsabilidad del driver mantener la
coherencia de `nlink` (`add_link`/`drop_link`). `link` en overlay exige
materializar el target lower con copy-up; los alias lower que nunca se copiaron
no se unifican. `filesystem_id` permite rechazar `link`/`rename` fuera del
montaje y `relative_path` da al driver nativo la ruta de destino.

## 3. Identidad de caché e invalidación

`Inode::cache_id()` devuelve `Option<(fs_id, ino)>`. Cada instancia de
`Tmpfs`, `Ext4Fs` y `CpioFs` recibe un `fs_id` único de `next_fs_id()`, de modo
que el page cache del kernel indexa por `(fs_id, ino, página)` sin colisiones
entre montajes. `devfs`, `procfs`, `sysfs`, overlay y 9p devuelven `None`.

`Inode::cache_sharable()` decide si un mapeo de solo lectura puede apuntar al
frame del page cache o necesita una copia privada:

| Driver | `cache_sharable` | `shared_writable` | Motivo |
|---|---|---|---|
| `CpioFs` (`CpioInode`) | `true` | `false` (default) | initramfs inmutable; los datos son `&'static [u8]` |
| `Ext4Fs` (`Ext4Inode`) | `true` en RO | `false` (default) | montaje read-only para compartir; el kernel no escribe de vuelta |
| `tmpfs` (`TmpInode`) | `false` (default) | `true` | mutable; el kernel comparte páginas y hace writeback al desmapear/`msync` |
| `ninep` (`NinePInode`) | `false` | `false` (default) | `cache_id = None`; cada lectura/escritura vuelve al share |
| `overlay`, `devfs`, `procfs`, `sysfs` | `false` (default) | `false` (default) | contenido mutable o sin identidad de caché |

`cache_sharable` decide la compartición de páginas en mapeos de solo lectura.
`shared_writable` decide si un mapeo `MAP_SHARED` puede ser escribible; su
default es `false` y el kernel rechaza `MAP_SHARED|PROT_WRITE` con `EINVAL`.
Solo `TmpInode` devuelve `true` hoy, y mantiene `cache_sharable = false`.

Para un inodo `shared_writable`, los mapeos `MAP_SHARED` (también los de solo
lectura) fijan las páginas del page cache con `pin_page` y las mapean con PTE
`SHARED`; los `MAP_PRIVATE` siguen usando copia privada. El kernel marca la VMA
con `shared_dirty` si alguna vez tuvo `PROT_WRITE` y, al desmapear/`exit` o en
`msync`, escribe cada página pinneada de vuelta con `Inode::write(offset,
data)`, limitada al tamaño actual del inodo (no extiende el fichero). El
writeback ocurre antes de `unpin_range` porque `write`/`truncate` de tmpfs
llaman `notify_modified` y la invalidación salta las páginas pinneadas; tras
soltar el pin se invalida el inodo para no dejar páginas obsoletas sin pin.

Coherencia y límites de los mapeos `MAP_SHARED` escribibles:

- Varios mapeos `MAP_SHARED` del mismo `(fs_id, ino)` comparten la misma página
  física del page cache y ven las escrituras entre sí.
- `mprotect` RO->RW sobre una VMA `MAP_SHARED` de un inodo `shared_writable`
  conserva el pin y el PTE `SHARED` y solo cambia los bits de protección. En
  inodos que no declaran `shared_writable`, `PROT_WRITE` sigue devolviendo
  `EINVAL` (o privatizando una VMA privada pinned, como antes).
- Un `write(2)` o `ftruncate(2)` concurrente actualiza los datos de tmpfs e
  invalida el page cache saltando las páginas pinneadas: el mapeo puede seguir
  viendo la página antigua hasta desmapear, y el writeback posterior puede
  sobrescribir el cambio hecho por `write(2)`. No hay seguimiento de páginas
  sucias ni bloqueo por página; el truncado sí se respeta porque el writeback
  se recorta al tamaño actual del inodo.
- `msync` es síncrono para `MS_SYNC` y `MS_ASYNC`, valida flags/alineación y
  hace el writeback del rango; `MS_INVALIDATE` se acepta sin efecto porque las
  páginas pinneadas por VMAs vivas no se pueden invalidar.
- No hay demanda de páginas: `mmap` materializa y fija todo el rango al crear
  la VMA o al pasar de `PROT_NONE` en `mprotect`.

Un fallo de `cache_sharable` o de `shared_writable` no invalida `cache_id`: el
kernel puede cachear la página y materializar una copia privada o rechazar la
escritura compartida según la política.

El adaptador ext4 mantiene además cachés propias por montaje, independientes de
la identidad de page cache: la de bloques (`ext4_fs/block_cache/mod.rs`) y la de
directorios (`ext4_fs/dir_cache.rs`, `BTreeMap<String, DirSlot>` por inodo de
directorio con presupuesto global de 16384 entradas, expulsión LRU y snapshot
`Arc<Vec<DirEntry>>` del listado completo con su tabla `Pending`).
La tabla de inodos (`ext4_fs/inode_cache.rs`) guarda `Weak<InodeSlot>`: los
slots los poseen los handles vivos y las entradas de la caché de directorios;
`release` retira la entrada débil cuando se suelta el último handle. `lookup`
consulta la caché de directorios (hit, pendiente o ausente) y resuelve solo el
componente pedido; `readdir_cached` devuelve el snapshot compartido o lo
construye una vez con `Ext4::for_each_entry_in` (streaming por bloques con
nombre prestado) e instala snapshot y tabla de nombres bajo el lock del
filesystem; las mutaciones (create/mkdir/unlink/rmdir/symlink/hard_link/rename)
invalidan el directorio afectado y descartan el snapshot. `readdir` conserva la
API `Vec<DirEntry>` clonando el snapshot. El VFS sigue sin dentry cache global;
los paths absolutos sin symlinks ni `.`/`..` usan un walker lineal con un solo
buffer canónico y `mount_snapshot_absolute` evita renormar el path ya canónico.

`set_modify_hook(hook)` instala un callback global que se invoca tras
`write`/`truncate` de tmpfs y antes de eliminar un hijo con `unlink`/`rmdir`.
El kernel lo usa para invalidar las páginas cacheadas; el hook se copia fuera
del lock y se llama sin mantenerlo. Los hard links comparten el mismo
`cache_id`, de modo que invalidar uno invalida las páginas de todos; los
cambios de metadata (`chmod`/`chown`/`set_times`) no notifican porque no
modifican las páginas de datos. `rename` tampoco notifica: reutiliza el inodo y
su identidad de caché.

## 4. CpioFs

`CpioFs::new(prefix, entries)` recibe `CpioEntrySpec { name, mode, data }` ya
parseadas (el parser newc vive en `kernel-libs` y lo usa `kernel`). Indexa solo
el subárbol bajo `prefix`, sintetiza directorios padre, asigna inos
deterministas sobre rutas ordenadas (root 1), conserva los datos como slices
`&'static [u8]`, incluye `.`/`..` en `readdir`, modela las entradas `S_IFLNK`
con su payload y expone `cache_id`. Las mutaciones y los getters de metadata
quedan como `NotSupported`/defaults (`ENOSYS`/`0/0/1/cero`); el kernel corta
las rutas de escritura con `EROFS` porque el montaje es `RDONLY`.

## 5. Resolución de paths

`path::normalize` es léxica y no sigue symlinks:

- colapsa `//`, `.` y `..`;
- en paths absolutos `..` nunca sube de `/`;
- en relativos conserva `..` iniciales;
- rechaza NUL, componentes de más de 255 bytes, paths de más de 4096 bytes y
  profundidad mayor que `MAX_DEPTH` (`ELOOP`).

`path::resolve_at(cwd, path)` normaliza `cwd`, concatena el path relativo y
normaliza otra vez, de modo que `../../..` se recorta en `/`.

`Vfs::resolve` y `Vfs::resolve_relative` (y sus variantes `*_nofollow`) usan un
path walk que sí sigue symlinks: cada componente se busca con `Inode::lookup` y,
si el inodo es `FileType::Symlink` (y no es el componente final con
`follow_final = false`), se lee su payload como `size()` + `read(0, ...)` y se
expande en el mismo walk. Los targets relativos continúan desde el directorio
del enlace; los absolutos se anclan en la raíz lógica (`/` o el prefijo de
chroot) y `..` retrocede en la pila de directorios sin escapar de ella. Más de
`MAX_SYMLINKS` (40) enlaces devuelven `ELOOP`; un enlace colgante devuelve
`NotFound` al seguirlo. `resolve_nofollow`, `resolve_from_root_nofollow` y
`walk_mount_nofollow` mantienen el enlace final sin resolver (contrato de
`lstat`/`readlink`/`O_NOFOLLOW`), y `walk_mount` sobrescribe los symlinks dentro
de la instantánea de un montaje anclando los targets absolutos en el target del
montaje. `tmpfs`, cpio, procfs, overlay, sysfs, 9p y devfs exponen symlinks con
ese contrato (`size()` = longitud del target y `read` del payload).

`Vfs::resolve` exige path absoluto. `Vfs::resolve_relative` aplica
`resolve_at`. El montaje ganador es el de prefijo más largo; el path restante
se recorre componente a componente con `Inode::lookup`. Los enlaces mágicos
`/proc/<pid>/ns/{mnt,uts}` (`mnt:[id]`/`uts:[id]`) se resuelven en `kernel` en
la resolución de paths y en `access`, no en este crate. Este crate no resuelve
`dirfd` ni implementa `flock`: el kernel guarda la ruta absoluta del descriptor
en su `FileObject` y mantiene la tabla de advisory locks; aquí solo se aporta
el `cache_id` del inodo que usa `flock` como clave.

Para no mantener el lock global durante I/O lento, `Vfs::mount_snapshot(path)`
clona el `MountPoint` ganador y devuelve el path normalizado; el llamador
suelta el lock y recorre con `vfs::walk_mount(&mount, path)`. El kernel usa
este camino en `stat_path`/`open_file`, de modo que los `lookup` de ext4 leen
el bloque sin el lock del registro de montajes. `create` y `mkdir` siguen
resolviendo bajo lock porque solo se usan con tmpfs.

## 6. Montajes

- `MountPoint::new` normaliza el target, exige que sea absoluto y asigna un
  `id` monotónico (nunca 0). `covering_mount`/`mount_id_for_path` resuelven el
  montaje que cubre una ruta para `statx` y `fdinfo`. `MountPoint::bind_at`
  clona raíz/flags/nombre con un ID nuevo y `moved_to` conserva el ID al mover.
- `Vfs::mount` sobremonta: elimina el montaje exacto y los que cuelgan de ese
  target, y publica el nuevo. La tabla del namespace es plana: el montaje
  anterior queda tapado sin restauración al desmontar; el último gana.
- `Vfs::bind_mount(source, target, recursive, flags)` resuelve ambos paths,
  exige que los tipos coincidan (`ENOTDIR` si no) y clona el subárbol con
  `MS_REC`. El bind de fichero conserva el mismo inodo; el de directorio
  comparte raíz y los montajes hijos se remapean bajo el nuevo target.
- `Vfs::remount(target, flags, merge)` cambia la máscara `MountFlags::MUTABLE`.
  Con `merge` (bind remount) solo aplica los flags pedidos; sin `merge`
  reemplaza el conjunto mutable y permite quitar `RDONLY` con una petición
  vacía.
- `Vfs::move_mount` exige un target existente, mueve el montaje exacto y
  conserva su identidad; si el target ya estaba montado, lo reemplaza.
- `Vfs::umount` rechaza `/` con `Busy`, exige coincidencia exacta y devuelve
  `Busy` si hay montajes hijos. `Vfs::umount_detach` (`MNT_DETACH`) elimina el
  montaje y su subárbol sin comprobar esos hijos.
- `MountFlags` es interno del kernel, no el ABI `MS_*` de `mount(2)`; la
  traducción de `MS_*` (incluidos `MS_BIND`/`MS_REC`/`MS_MOVE`/`MS_REMOUNT` y
  la propagación como no-op) vive en el crate `kernel`.
- `MountPoint`/`MountNamespace` añaden `attrs.rs` (`flags_from_mount_attrs`
  para `fsmount`, `validate_mount_attrs`, `MountAttrUpdate { set, clear }` y
  `apply_mount_attr_update` para `mount_setattr`; `NOSYMFOLLOW` se acepta e
  ignora, `IDMAP` y bits desconocidos `EINVAL`) y `tree.rs`
  (`open_tree`: `OpenTree::Reference` o `DetachedMountTree` aislado;
  `clone_mount_tree(target, recursive)` rebasa los descendientes bajo `/`;
  `attach_mount_tree` remapea bajo el destino con IDs nuevos sin tocar el
  origen).
- `Vfs` delega en `MountNamespace` y añade `namespace()`, `namespace_mut()`,
  `from_namespace`, `into_namespace`, `replace_namespace`,
  `clone_namespace`, `set_propagation`, `set_mount_attrs`, `open_tree`,
  `clone_mount_tree`, `attach_mount_tree` y `mounts()`.
- `MountFlags::RDONLY` se aplica en `Vfs::open`: abrir para escritura devuelve
  `EROFS`. El kernel también comprueba el flag antes de `mkdir`, `mknod`,
  `symlink`, `link`, `rename`, `chmod`, `chown`, `set_times` y
  `setxattr`/`removexattr` de ruta; `unlink`/`rmdir` dependen del driver.
- `NinePFs::mount` devuelve la raíz ya adjunta; el tag del share lo fija
  `NinePFs::new(channel, tag)` y el kernel monta en `/host` con
  `MountFlags::empty`, de modo que las mutaciones llegan al share. El montaje 9p
  no se elige desde `mount(2)`; lo compone el arranque.
- `MountNamespace` encapsula la tabla y es clonable (`unshare()` copia
  entradas e IDs y aísla los cambios posteriores); `MountNamespaceRegistry`
  mantiene el namespace inicial (`initial_namespace`,
  `install_initial_namespace`, `set_initial_namespace`,
  `unshare_mount_namespace`). `mount`, `mount_fs`, `mount_fs_with_data`,
  `bind_mount`, `remount`, `move_mount`, `umount`, `umount_detach`,
  `set_mount_attrs` y propagación viven en el namespace. El kernel expone un
  namespace de montaje por proceso (`unshare`/`setns` de `CLONE_NEWNS`).
- La propagación (`MountPropagation`: `Shared`/`Slave`/`Private`/`Unbindable`)
  se valida y se acepta como no-op privado; no hay shared-subtrees reales. El
  kernel traduce `MS_SHARED`/`MS_SLAVE`/`MS_PRIVATE`/`MS_UNBINDABLE` a esa
  API. Rename/link se limitan
  al mismo filesystem: el kernel compara `filesystem_id` y devuelve `EXDEV`, y
  el driver puede rechazarlo con `NotSupported`. 9p expone `filesystem_id` y
  `relative_path`, así que participa en `link`/`rename` nativos aunque su
  `cache_id` siga siendo `None`.
