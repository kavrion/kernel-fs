# kernel-fs — filesystems

Volver al [índice](../tecnica.md).

## 1. tmpfs

Cada nodo `TmpInode` guarda:

- `ino`, `parent` (`AtomicU64` para rename), `fs_id` y un `Arc<AtomicU64>` para
  asignar inodos hijos;
- `SpinLock<FileMeta>` con `mode`, `uid`, `gid`, `nlink`, `atime`, `mtime` y
  `ctime`;
- `SpinLock<NodeData>` con `File(Vec<u8>)`, `Dir(BTreeMap<String, ...>)`,
  `Symlink(String)` o `Fifo`;
- `SpinLock<BTreeMap<String, Arc<[u8]>>>` con los xattrs del inodo.

Los locks son por nodo, no globales. `readdir` devuelve `.` y `..` seguidos de
los hijos en orden determinista. Las escrituras dispersas rellenan con ceros y
el tamaño máximo por fichero es 64 MiB (`EFBIG`). `write`/`truncate` usan
`try_reserve` y devuelven `NoMemory` si falla la reserva; no hay `unwrap` en
código de kernel. Una FIFO no tiene buffer en el inodo: `read`/`write`/`truncate`
directos devuelven `ENXIO`/`EINVAL` porque la E/S la resuelve la capa de
descriptores del kernel.

### Metadatos y enlaces

- **Metadatos**: `FileMeta::new` arranca con `uid = gid = 0`, `nlink = 1` y los
  tres timestamps a cero. `metadata_for` los lee con los getters; `stat`/`statx`
  los reportan. `set_mode` conserva los bits de tipo y recorta a `0o7777`;
  `set_owner` fija uid/gid; `set_times` acepta `Option<Timespec>` y actualiza
  `ctime` con el nuevo `mtime`. `write`/`truncate` **no** actualizan `mtime`
  todavía.
- **Symlinks**: `symlink(name, target)` valida el nombre y que el target no esté
  vacío, no tenga NUL y quepa en `MAX_PATH_LEN`; crea un nodo `S_IFLNK | 0777`
  cuyo `size()` es la longitud del target. `read` devuelve el payload y
  `readlink` (en el kernel) lo copia sin NUL.
- **Hard links**: `hard_link(name, target)` rechaza directorios con `EPERM`,
  inserta el mismo `Arc` y llama a `add_link`; si el incremento falla, retira la
  entrada. `unlink` llama a `drop_link`, de modo que `nlink` refleja los nombres
  vivos. Los enlaces comparten `cache_id` y datos.
- **Rename**: `take_child` retira el nombre sin tocar `nlink`; `put_child`
  inserta un inodo existente y `set_parent` actualiza el padre cacheado. El
  kernel compone el rename con estas tres operaciones y restaura el nombre
  original si la inserción falla. No hay rename entre filesystems distintos ni
  validación completa de ciclos/tipos POSIX.
- **Directorios**: `mkdir`/`rmdir` no modifican `nlink` del padre; `rmdir` exige
  que el directorio esté vacío en la vista de `readdir`.

### Nodos con `mknod`

`TmpInode::mknod(name, mode, dev)` valida el nombre y crea el nodo en el
directorio bajo el mismo lock que `create`/`mkdir`:

| Tipo (`mode & S_IFMT`) | Resultado |
|---|---|
| `S_IFREG` | `FileType::File` con `NodeData::File(Vec::new())`; fichero vacío y escribible |
| `S_IFIFO` | `FileType::Fifo` con `NodeData::Fifo`; sin buffer propio |
| `S_IFCHR`, `S_IFBLK`, `S_IFSOCK` | `EOPNOTSUPP`; no se crean nodos a medias |
| otro | `EINVAL` |

Los permisos de `mode` se conservan (incluidos los bits de tipo) y `dev` se
ignora: no hay números de dispositivo en el VFS. Un nombre existente devuelve
`EEXIST`, un nodo no directorio `ENOTDIR` y un nombre inválido el error de
`path::validate_name`. La FIFO aparece en `readdir` como `FileType::Fifo`;
`stat`/`statx` reportan `S_IFIFO` y su modo real. La E/S directa sobre el inodo
FIFO devuelve `ENXIO` (lectura/escritura) o `EINVAL` (truncado): el kernel
intercepta la apertura en `fd/fifo.rs` y comparte un `Pipe` por inodo, como se
describe en la documentación de `kernel`. Overlay hereda `NotSupported` para
`mknod`; ext4 lo hereda también, pero create/mkdir/unlink/rmdir/rename/truncate
funcionan sobre un montaje read-write. Solo tmpfs implementa `mknod`.

### Xattrs

`TmpInode` guarda los atributos extendidos en un `BTreeMap` propio, fuera de
`NodeData`, para que `write`/`truncate`/`chmod` no los toquen y para que todos
los hard links (que comparten el mismo `Arc<TmpInode>`) vean los mismos
atributos. Solo se acepta el namespace `user.*`; `trusted.*`, `security.*`,
`system.*` y prefijos desconocidos devuelven `EOPNOTSUPP`. El nombre vacío,
`user.` sin sufijo o con NUL es `EINVAL`, más de 255 bytes `ERANGE`, el valor máximo es 64 KiB (la
lista de nombres también) y cada inodo tiene un presupuesto de 64 KiB para la
suma de valores (`TMPFS_XATTR_BUDGET`); pasarse devuelve `ENOSPC`. `set_xattr` solo acepta
`XATTR_CREATE` y `XATTR_REPLACE` (ambos o bits desconocidos `EINVAL`); crear un
atributo existente es `EEXIST` y reemplazar uno ausente `ENODATA`. `get_xattr`
y `remove_xattr` de un nombre inexistente devuelven `ENODATA` y `list_xattrs`
devuelve los nombres en orden del `BTreeMap`.

Errores principales: `ENOTDIR`, `EISDIR`, `ENOTEMPTY`, `EEXIST`, `ENOENT`,
`EPERM` (hard link a directorio), `EINVAL` (target de symlink inválido),
`EFBIG`, `ENOMEM`, `EOPNOTSUPP` (namespace no soportado), `ENODATA` (xattr
ausente), `ERANGE` (nombre largo), `E2BIG` (valor grande) y `ENOSPC`
(presupuesto de xattrs).

## 2. procfs

`ProcFs` expone un árbol read-only con contenido resuelto bajo demanda. El
crate `kernel` registra un `ProcBackend` object-safe (`set_backend`) que
suministra uptime, meminfo, mounts, ids de proceso, `ProcProcess` (estado,
cmdline, maps, exe, fds), `self_pid` y `readlink`. Los inodos dinámicos
consultan el backend en `read`/`readdir`/`lookup`, mientras que
`/proc/self` es un directorio alias resuelto al pid actual.

Archivos soportados: `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`,
`mounts`, `/proc/<pid>/{stat,status,cmdline,maps,exe,fd,fd/N,fdinfo,fdinfo/N}`
y `/proc/self/...`. `fdinfo/N` es un fichero regular con `pos:`, `flags:`
(octal con prefijo 0), `mnt_id:`, `ino:` y, para pidfds, `Pid:\t<pid>`; el
backend rellena `ProcFdInfo` y procfs solo formatea. Un descriptor ausente en
`lookup` devuelve `NotFound` (`-ENOENT`); el backend devuelve `None` para un
fd cerrado y el nivel de descriptores conserva `-EBADF`. Si no hay backend, se
mantiene un árbol estático de fallback con el contenido anterior para no
romper el boot ni los tests.

Limitaciones: `MemTotal` es una cota inferior del allocator, `PageTables` y
`Buffers` quedan a 0, `starttime` es 0, un hijo sin `execve` muestra cmdline
vacía, `fd/N` de fichero usa `file:[N]` y `mounts` usa el nombre del driver como
source. `fdinfo` de pipes, sockets y pidfds reporta el `mnt_id` del montaje
raíz porque esos objetos no tienen ruta montada propia; los ficheros usan la
ruta guardada al abrir, que puede quedar obsoleta tras un rename o un cambio de
montaje. El `ino` y el `Pid:` sí son reales.

## 3. devtmpfs

`DevFs::mount` reconstruye en cada llamada un árbol fijo de ocho nodos de
carácter bajo un `DevDirectory` raíz (`S_IFDIR | 0o755`, inodo 1). Los
dispositivos de bloque no están en ese árbol: se resuelven desde un registro
global independiente del montaje.

| Nodo | Modo | `read` | `write` |
|---|---|---|---|
| `null` | `S_IFCHR \| 0o666` | 0 (`EOF`) | descarta, devuelve `len` |
| `zero` | `S_IFCHR \| 0o666` | rellena con ceros | descarta, devuelve `len` |
| `full` | `S_IFCHR \| 0o666` | rellena con ceros | `ENOSPC` |
| `random` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `urandom` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `console` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `tty` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `ptmx` | `S_IFCHR \| 0o666` | `ENXIO` (la apertura real la intercepta `kernel`) | `ENXIO` |

Cada `DevInode` guarda `ino`, `mode`, `DevKind` y un `AtomicU64` de estado
sembrado con `kernel_core::cpu::rdtsc() ^ ino`. El generador es xorshift64*:
**no es un CSPRNG** y solo sirve para datos de arranque que no deben repetirse
(`getrandom` sigue teniendo su propio camino). `size()` es siempre 0 y
`read`/`write` ignoran el offset.

`console` y `tty` delegan en dos function pointers globales instalados con
`set_console_io(write, read)`. La instalación es única: la segunda llamada
devuelve `AlreadyExists`. Sin callbacks ambas operaciones devuelven `ENXIO`.
El callback de lectura puede bloquear hasta el primer byte; el kernel lo
implementa sobre `serial_read` (COM1, polling y drenaje de lo disponible). Los
callbacks se copian fuera del `SpinLock` antes de invocarlos para no mantenerlo
durante una lectura bloqueante.

El directorio raíz solo implementa `lookup` y `readdir` (`.`/`..` más los
nodos en orden de `BTreeMap`); `create`, `mkdir`, `unlink`, `rmdir`, `truncate`
y las operaciones de lectura/escritura sobre directorios devuelven
`NotSupported`.

### Registro de dispositivos de bloque

`devfs.rs` mantiene `BLOCK_DEVICES: SpinLock<BTreeMap<String, BlockEntry>>` y un
contador de inodos desde 256. El registro es global y no depende del montaje:
registrar antes o después de `DevFs::mount` produce el mismo nodo, y retirar la
entrada oculta el nodo de inmediato porque `lookup`/`readdir` consultan el mapa
vivo. La API pública es:

| Función | Contrato |
|---|---|
| `register_block_device(name, device, size_bytes, read_only)` | valida el nombre (`InvalidArgument`) y rechaza duplicados o nombres de nodo fijo (`AlreadyExists`); crea la entrada |
| `unregister_block_device(name)` | retira la entrada; nombre ausente `NotFound` |
| `block_device(name)` | clona el `Arc<dyn BlockDevice>` para que la E/S no corra bajo el candado del registro; ausente `NotFound` |
| `block_device_names()` | devuelve los nombres ordenados |
| `reset_block_devices()` | vacía el registro y reinicia el contador (tests/limpieza) |

`BlockInode` publica `S_IFBLK | 0o660`, `size()` igual a `size_bytes` y
`file_type = BlockDevice`. `read(offset, buffer)`:

- devuelve 0 para un buffer vacío;
- en caso contrario exige `offset` y `length` múltiplos de 512 y no vacíos
  (`InvalidArgument`);
- comprueba que `offset + length` no desborde ni supere `size_bytes` si es
  distinto de cero;
- reenvía a `crate::block::read_sectors`, que tolera dispositivos con bloque
  lógico mayor.

`write` devuelve `EROFS` cuando `read_only` es verdadero y `EOPNOTSUPP` cuando el
registro es escribible; `truncate` devuelve `EROFS` en ambos casos. El nombre
debe ser no vacío, de un solo componente (`/` y NUL prohibidos), distinto de `.`
y `..`, de como mucho 255 bytes (`NAME_MAX`) y no puede coincidir con `pts` ni
con los nodos fijos (`null`, `zero`, `full`, `random`, `urandom`, `console`,
`tty`, `ptmx`). No hay major/minor reales (`rdev` no se modela), ni eventos
hotplug/`uevent`, ni un modelo de dispositivos: el kernel publica `vda` y
`vdaN` y el registro permanece de solo lectura.

## 4. overlay

`OverlayFs::new(lower, upper, work)` recibe tres `InodeRef` ya resueltos y
valida que los tres sean directorios (`ENOTDIR`). `FileSystem::mount` devuelve
la raíz del overlay; con `MountFlags::RDONLY` no consulta ni escribe en upper y
toda mutación devuelve `EROFS`. El workdir se conserva en el driver pero no se
usa todavía: no hay copy-up transaccional ni recuperación tras corte.

### Modelo

Cada `OverlayInode` guarda:

- `upper: SpinLock<Option<InodeRef>>` y `lower: Option<InodeRef>`;
- el nombre y un `Option<Arc<OverlayDir>>` hacia el directorio padre;
- para directorios, un `OverlayDir` con su propio upper, el padre y el inodo
  sintético, de modo que el copy-up pueda crear la cadena de directorios upper
  que falte sin referencias cíclicas.

`ino` es sintético: el de upper si existe; si solo existe en lower,
`lower.ino() ^ LOWER_INO_FLAG` (bit 63) para no colisionar con los inodos de
upper. Los getters `mode`, `uid`, `gid`, `nlink`, `atime`, `mtime` y `ctime`
delegan en upper si existe y, si no, en lower, de modo que `stat`/`statx`
reflejan los metadatos efectivos. El copy-up copia `atime`/`mtime`; `ctime` lo
genera la operación en upper. La implementación no usa `unsafe`.

### Operaciones

| Operación | Semántica |
|---|---|
| `lookup` | Comprueba primero el whiteout `.wh.<name>` en upper; si existe, `ENOENT` aunque hubiera entrada upper. Después busca en upper y cae a lower. Las entradas upper `.wh.*` nunca son visibles. |
| `readdir` | Fusiona upper (sin `.wh.*`) y lower (sin las entradas ocultas por whiteout o por una entrada upper), añade `.`/`..` y ordena por nombre con `BTreeMap`. |
| `read` | Upper si existe; si no, lower. Directorio devuelve `EISDIR`. |
| `write`/`truncate` | Solo ficheros regulares. Si el fichero solo está en lower, crea la entrada en upper, copia los datos por bloques de 512 bytes y aplica la escritura/truncado. |
| `symlink` | Crea el enlace en upper (copy-up de la cadena de padres); si había un whiteout lo retira y, si la creación falla, lo restaura. El target se valida como en tmpfs. |
| `hard_link` | Materializa el target con `materialize_upper` (copy-up si solo existe en lower), exige el mismo backing (`cache_id`) y crea el enlace en el directorio upper. Rechaza directorios con `EPERM`; retira el whiteout del nombre nuevo y lo restaura si el enlace falla. Los alias lower que nunca se copiaron no quedan unificados. |
| `materialize_upper` | Devuelve el inodo upper si existe; si no, copia el lower (datos, symlink, modo, owner, tiempos y xattrs) y lo cachea. Es la pieza que usan `hard_link`, `put_child` y `set_parent`. |
| `take_child` | Retira un nombre del upper sin tocar `nlink` (rename). Si el fichero solo está en lower, lo copia primero; si también existe en lower, deja un whiteout del nombre anterior. Los directorios devuelven `EXDEV`; un fallo al crear el whiteout restaura el nombre. |
| `put_child` | Inserta un inodo existente bajo un nombre sin tocar `nlink`. Materializa el origen si es un overlay lower-only, exige el mismo `cache_id`, retira el whiteout del destino y lo restaura si la inserción falla. |
| `set_parent` | Actualiza el padre cacheado del inodo upper; un inodo solo-lower es no-op. |
| `create`/`mkdir` | Escriben en upper; si existe una entrada lower visible devuelven `EEXIST`; si había un whiteout lo retiran antes de crear. Crear dentro de un directorio solo-lower copia primero el directorio (y sus padres) a upper con el modo y permisos del lower. |
| `set_mode`/`set_owner`/`set_times` | Hacen copy-up del fichero, symlink o cadena de directorios y aplican el cambio en upper; `UTIME_OMIT` conserva el tiempo del lower. |
| `get_xattr`/`list_xattrs` | Leen el backing efectivo: upper si ya está materializado, lower en caso contrario. |
| `set_xattr`/`remove_xattr` | Fuerzan copy-up del inodo y aplican el cambio en upper. Los ficheros y symlinks copian todos sus xattrs lower en el copy-up; los directorios suben con `ensure_upper` (modo, owner y tiempos) sin copiar sus xattrs. |
| `unlink` | Si hay entrada upper, la borra; si además existe en lower, crea `.wh.<name>`. Si solo existe en lower, crea el whiteout. Directorios devuelven `EISDIR`. |
| `rmdir` | Exige un directorio vacío en la vista fusionada; elimina la entrada upper (incluidos sus whiteouts internos) y crea `.wh.<name>` si queda una copia lower. |

Errores principales: `EROFS` sin upper escribible, `ENOTDIR`, `EISDIR`,
`ENOTEMPTY`, `EEXIST`, `ENOENT`, `ENAMETOOLONG` (nombres que no caben en un
whiteout), `EPERM` (hard link a directorio), `EXDEV` (rename de directorio o
cruce de `cache_id`) y `EOPNOTSUPP` si el backing no implementa xattrs.

### Límites

- Sin ACLs, `security.capability`, opaque dirs, `redirect_dir`, `index`,
  `metacopy` ni workdir real. El copy-up de ficheros y symlinks preserva datos,
  modo, owner, `atime`/`mtime` y xattrs; `ensure_upper` copia modo, owner y
  tiempos de los directorios lower, pero no sus xattrs.
- El rename de directorios devuelve `EXDEV`: haría falta metadata
  redirect/opaque para no corromper las capas. El rename de ficheros sí está
  soportado y deja whiteout del nombre anterior cuando el origen existía en
  lower.
- Un hard link a un target solo-lower lo materializa primero en upper. Los
  alias lower que nunca se copiaron no se unifican: cada nombre mantiene su
  inodo lower hasta que se copia.
- `ensure_upper` crea la cadena de padres en upper con el modo, owner y
  `atime`/`mtime` del lower, pero no copia el contenido del directorio ni sus
  xattrs: los hijos siguen leyéndose de lower hasta que se copian.
- El prefijo `.wh.` está reservado en upper: `create`/`mkdir`/`symlink`/
  `hard_link`/`put_child`/`unlink`/`rmdir` lo rechazan con `EINVAL`. Una entrada
  lower llamada `.wh.*` queda oculta si upper tiene el whiteout correspondiente.
- Sin semántica completa de ficheros abiertos y desenlazados; el kernel corta
  las rutas nuevas sobre un montaje `RDONLY` con `EROFS`.
- Sin page cache: cada lectura de lower va al inodo subyacente.
- La implementación se reparte en `overlay.rs` (~767 líneas) y los módulos
  `overlay/copy.rs`, `overlay/links.rs` y `overlay/xattr.rs`; los tests viven en
  `overlay/tests.rs`.

## 5. ext4

### 5.1 Sonda on-disk (`ext4.rs`)

Estructuras `#[repr(C)]` que replican el prefijo on-disk:

- superbloque: 104 bytes, magic en el offset 56 (`0xEF53`);
- inodo: 160 bytes;
- extent header/extent/idx: 12 bytes, magic `0xF30A`.

`Ext4Superblock::parse` valida tamaño y magic; `Ext4Inode::parse` solo tamaño;
los extent headers validan magic, contadores y profundidad.
`Ext4Superblock::validate` comprueba contadores no nulos, tamaño de bloque
(`1024 << log_block_size`, log <= 6) y tamaño de inodo.
`mount_ro(source, superbloque)` parsea, valida y devuelve `NotSupported`.
`probe(image)` lee el superbloque en el offset 1024. El journal no se reproduce.

### 5.2 Montaje ext4 (`ext4_fs.rs`)

`kernel-fs` depende de `libs/ext4-ro` por path. El adaptador tiene estas piezas:

- `block::BlockDevice`: `block_size() -> u32`, `read_blocks(first, buf)` y, de
  forma opcional, `is_writable()`/`write_blocks()`/`flush()`. Los métodos de
  escritura tienen default `false`/`EROFS`/no-op, así que los drivers de solo
  lectura siguen compilando y fallan cerrados.
- `PartitionDevice` traduce el rango de la partición y reenvía lectura y
  escritura al dispositivo padre cuando este es escribible.
- `Ext4Device` envuelve `Arc<dyn BlockDevice>` e implementa `BlockDevice` y
  `WritableBlockDevice` de `ext4-ro`; cualquier error del bloque se traduce a
  `ext4_ro::Error::Io` (salvo `NoMemory`/`InvalidArgument`).
- `Ext4Fs::new(device)`: llama `ext4_ro::Ext4::mount`, valida el inodo raíz
  (`ino` 2), guarda el parser y el dispositivo dentro de
  `Arc<SpinLock<Ext4<Ext4Device>>>` y recuerda si el dispositivo es escribible.

`Ext4Inode` guarda el `Arc` del estado, `writable`, la ruta absoluta dentro del
sistema de ficheros (`/` es la raíz del montaje), `ino`, `mode` (incluye bits
de tipo), `size` atómico y `FileType`. Las operaciones son:

| Operación | Implementación |
|---|---|
| `ino`/`mode`/`size`/`file_type` | Metadatos capturados al crear el inodo; `size` se actualiza tras `write`/`truncate`. |
| `lookup(name)` | `ext4.lookup(ino, name)` y ruta hija `parent/name`. |
| `readdir()` | `ext4.readdir(path)` y mapeo de `DirEntry`/`FileType`. |
| `read(offset, buf)` | `ext4.inode(ino)` y `ext4.read_at`; para symlinks, `ext4.readlink(path)`. |
| `write(offset, data)` | Lee el contenido actual, hace splice (rellena huecos con cero) y reescribe con `set_len(0)` + `write_file_data`; O(size). |
| `create`/`mkdir` | `create_file`/`mkdir` con `CreateOptions` (modo, uid/gid 0, timestamp real). |
| `unlink`/`rmdir`/`rename` | `unlink`/`rmdir`/`rename` por ruta absoluta interna; `rename` valida `EXDEV` por `fs_id`. |
| `symlink`/`hard_link` | `symlink` y `hardlink`; el hard link usa `relative_path()` del inodo destino. |
| `truncate(size)` | `set_len(ino, size, time)` y actualización del tamaño. |
| `cache_id`/`cache_sharable` | `(fs_id, ino)`; compartible solo en montajes de solo lectura. |
| `mknod`/`take_child`/`put_child`/`set_mode`/`set_owner`/`set_times` | heredan el default `NotSupported` (`ENOSYS`). |
| `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr` | heredan el default `EOPNOTSUPP`. |

Los getters `uid`/`gid`/`nlink`/`atime`/`mtime`/`ctime` también heredan los
defaults (`0/0/1/cero`), así que `stat`/`statx` sobre ext4 siguen mostrando esos
valores hasta que el adaptador lea los metadatos on-disk. Las rutas de mutación
sobre un montaje `RDONLY` se cortan en el VFS con `EROFS` antes de llegar al
inodo; además, `Ext4Inode` comprueba `writable` como segunda barrera.

El lock del ext4 cubre dispositivo y parser y se toma durante el I/O; el VFS
no se toca desde los inodos. `Ext4Fs` implementa `FileSystem` con nombre
`ext4`; `mount` acepta lectura/escritura solo si el dispositivo es escribible
(si no, `EROFS`) y devuelve la raíz ya montada; `statfs` lee los contadores
libres actuales del superbloque (`blocks_free`, `blocks_available`,
`files_free`).

Los errores de `ext4-ro` se traducen a `KernelError`: `NotFound`,
`ENOTDIR`, `EISDIR`, `ENAMETOOLONG`, `ELOOP`, `NoMemory`, `NotSupported` para
features no soportadas y `Corrupted`/`Io` para el resto. Los errores de
escritura añaden `ENOSPC`, `EEXIST`, `EFBIG`, `ENOTEMPTY`, `EMLINK` y `EINVAL`
(rename inválido).

Limitaciones: sin journal replay ni consistencia ante caídas (la librería no
escribe el journal), sin page cache ni caché de inodos/extents, sin xattrs,
ACLs ni `mknod`; los directorios htree se rechazan con `NotSupported`; un solo
dispositivo por montaje; cada lectura vuelve al disco. Las escrituras offset
son reescrituras completas. El `barrier` del bloque es no-op en virtio-blk
legacy porque no se negocia `VIRTIO_BLK_F_FLUSH`. El path walk del VFS no
resuelve los symlinks on-disk al recorrer componentes. El overlay es un driver
independiente y no envuelve a ext4.

## 6. btrfs

Superbloque de 200 bytes (prefijo de los 4096 on-disk), magic `_BHRfS_M` en el
offset 64. `probe(image)` lo lee en el offset `0x10000`. `validate` exige
magic válido, `total_bytes > 0`, `num_devices > 0`, `sectorsize` potencia de
dos y al menos 4096, y `nodesize` potencia de dos, `>= sectorsize` y
`<= 65536`. Un superbloque válido termina en `NotSupported`; nunca se escribe.

## 7. 9P2000.L read-write

### Modelo

`NinePFs::new(channel, tag)` recibe un `Arc<dyn NinePChannel>` y el nombre del
share (el mount tag de QEMU, por ejemplo `host0`). La implementación se reparte
en `ninep.rs` (fachada), `ninep/proto.rs` (protocolo y fids) y
`ninep/inode.rs` (inodos); `ninep/tests.rs` contiene los tests host. Negocia
`Tversion`:

- envía `msize = 8192` y la versión `9P2000.L`;
- acepta el `msize` del servidor acotado a `MAX_MSIZE` (8192) y exige un
  mínimo de 512;
- si la versión no es `9P2000.L`, devuelve `NotSupported`;
- respuestas truncadas, con `size` incoherente o con un tipo inesperado son
  `Corrupted`.

Después adjunta la raíz con `Tattach` (fid 0, `afid = NOFID`, `uname = "root"`,
`aname = tag`, `n_uname = 0`) y lee sus metadatos con `Tgetattr`
(`P9_GETATTR_BASIC`). `NinePFs` guarda el canal, `fs_id`, `msize`, un contador
`AtomicU32` de fids y el tag; `root()` devuelve la raíz ya construida y
`FileSystem::mount` la reutiliza. `sync()` envía `Tfsync` sobre la raíz, pero el
VFS no llama a este método (no hay `fsync`/`fdatasync` en la superficie de
syscalls).

`NinePInode` guarda `Arc<NinePState>`, la ruta relativa bajo la raíz (vacía en
la raíz), el `Qid` y un `Meta` mutable con `mode`, `size`, `uid`, `gid`,
`nlink`, `atime`, `mtime` y `ctime` leídos con `Tgetattr`. `ino()` es
`qid.path` y `file_type()` se deriva de `mode`. `cache_id()` devuelve `None` y
`cache_sharable()` es `false`, pero `filesystem_id()` devuelve `Some(fs_id)` y
`relative_path()` la ruta relativa, que el VFS usa para `link`/`rename`. No hay
ciclos `NinePFs` ↔ raíz: el estado se comparte por `Arc` y el filesystem puede
soltarse tras el montaje.

### Operaciones

Cada operación abre un fid temporal desde la raíz con `Twalk`, hace su
petición y lo cierra con `Tclunk`; `TempFid` implementa `Drop` para garantizar
el clunk incluso en error. `Twalk` acepta hasta 16 componentes por mensaje
(`MAX_WALK`) y `walk_path` trocea rutas más profundas; un walk parcial devuelve
`ENOENT` y un fid no vacío se libera igualmente. No hay caché de fids: una
operación nueva vuelve a caminar desde la raíz.

| Operación | Implementación |
|---|---|
| `lookup(name)` | valida el nombre con `path::validate_name`, camina desde la ruta actual, lee `Tgetattr` y construye el hijo |
| `readdir()` | abre el directorio con `Tlopen(O_RDONLY)`, llama a `Treaddir` con offsets crecientes y parsea los `dirent` de 9P2000.L; tipos 1/2/4/6/8/10/12 se mapean a FIFO/char/dir/block/file/symlink/socket |
| `read(offset, buf)` | rechaza directorios (`EISDIR`); un symlink se lee con `Treadlink`; el resto se abre con `Tlopen(O_RDONLY)` y se trocea en chunks de `msize - 11`; un `Rread` con `count` mayor que el payload es `Corrupted` |
| `write(offset, buf)` | rechaza directorios (`EISDIR`) y symlinks (`EINVAL`), abre con `Tlopen(O_WRONLY)` y envía `Twrite` en chunks de `msize - 23`; actualiza el `size` local y corta si el servidor acepta 0 bytes |
| `truncate(size)` | solo ficheros regulares; `Tsetattr` con `SETATTR_SIZE` |
| `create(name, mode)` | `Tlcreate` con `O_WRONLY|O_CREAT`; el modo conserva el tipo regular y los permisos |
| `mkdir(name, mode)` | `Tmkdir` con `S_IFDIR` y los permisos |
| `mknod(name, mode, dev)` | solo `S_IFREG` y `S_IFIFO`; el resto `EOPNOTSUPP`; `dev` no se usa y `Tmknod` envía major/minor 0 |
| `unlink`/`rmdir` | `Tunlinkat` con flags 0 o `AT_REMOVEDIR` |
| `symlink`/`readlink` | `Tsymlink` valida el target (no vacío, sin NUL y <= `MAX_PATH_LEN`); `Treadlink` lee el payload y lo acota |
| `hard_link(name, target)` | exige `relative_path` y el mismo `fs_id`; directorios `EPERM`; usa `Tlink` |
| `rename(old, new_parent, new)` | exige dos directorios y el mismo `fs_id`; usa un único `Trenameat` y devuelve `EXDEV` fuera del montaje |
| `set_mode` | `Tsetattr` con `SETATTR_MODE`; conserva los bits de tipo |
| `set_owner` | `Tsetattr` con `SETATTR_UID|SETATTR_GID` |
| `set_times` | `Tsetattr` con `SETATTR_ATIME`/`SETATTR_MTIME`; añade `ATIME_SET`/`MTIME_SET` solo para un tiempo explícito y omite el campo `None` |
| `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr` | `NotSupported` |
| `statfs` | `block_size = 4096`, `name_len = MAX_NAME_LEN`; el resto queda en 0 porque 9P no aporta capacidad portable en este cliente |

`rename` no reescribe los handles creados antes de la llamada: un
`NinePInode` guarda la ruta con la que se construyó y su siguiente operación
falla con `ENOENT` (o actúa sobre el nombre nuevo si el servidor lo reutiliza).
No hay dentry cache, así que un `lookup` nuevo resuelve el nombre actual. Esta
semántica es la documentada en `ninep.rs` y la que asume el VFS.

Los errores `Rlerror` se decodifican como errno y se envuelven con
`KernelError::Abi`; un código desconocido se convierte en `Io`. Cualquier
respuesta malformada (longitud, tipo, `qid`, `dirent` con nombre inválido,
offset que no avanza) devuelve `Corrupted`. La ruta se valida con
`MAX_PATH_LEN`/`MAX_DEPTH` y no se sigue ningún symlink: el path walk es
léxico.

### Límites

- Sin xattrs; `mknod` solo REG/FIFO y los nodos char/block/socket devuelven
  `EOPNOTSUPP`.
- `msize` máximo 8192, `Twalk` de 16 componentes y un fid temporal por
  operación; no hay caché de fids entre llamadas.
- `UTIME_NOW` fija la época porque el VFS lo traduce a `{0,0}` antes de llamar
  a `set_times`; los tiempos explícitos sí llegan al share.
- No hay `fsync`/`fdatasync` desde el VFS: `NinePFs::sync` existe, pero no está
  conectado a ninguna syscall. Cada `Twrite` es síncrono respecto al servidor.
- Sin page cache (`cache_id = None`), `flock` ni números de dispositivo.
- Los wrappers creados antes de un rename quedan obsoletos.
- El transporte debe implementar `NinePChannel`; el kernel aporta el virtio-9p
  legacy, con una petición en vuelo y polling. No hay virtio-fs.
- `statfs` es nominal; no hay capacidad real del share.

## 7.1 procfs: credenciales y OOM

`/proc/<pid>/oom_score` y `/proc/<pid>/oom_score_adj` existen para el backend
real y el fallback: se leen como `0\n` y `oom_score_adj` acepta escrituras
entre -1000 y 1000 (el valor no se persiste todavía). El montaje de `proc` ya
no fuerza `RDONLY`; el resto de nodos rechazan la escritura con `EROFS`.

## 8. cgroup2

El driver `Cgroup2Fs` publica una jerarquía unificada de cgroup v2 en memoria.
Cada `mount` crea un árbol vacío con raíz en el inodo 1; `mkdir` y `rmdir`
crean y retiran nodos, y cada directorio expone los atributos estándar. Los
directorios son `0755`, los atributos `0644`, todos con owner `0:0`. Los inodos
de atributo son sintéticos (`ATTR_INO_BASE + índice * 32 + atributo`). No hay
controladores reales: los límites se almacenan y se leen, pero no se aplican.

La implementación se divide en `src/cgroup2/mod.rs` (declaraciones y
re-exportaciones), `attr.rs` (nombres, payloads y validación), `state.rs`
(árbol y estado por nodo), `inode.rs` (VFS y montaje) y `hooks.rs` (callbacks
de PID). Los tests viven en `src/cgroup2/tests.rs` y `src/cgroup2/tests/`.

### Atributos core

Se mantienen `cgroup.controllers`, `cgroup.subtree_control`, `cgroup.procs`,
`cgroup.threads`, `cgroup.events`, `cgroup.type`, `cgroup.max.depth`,
`cgroup.max.descendants`, `cgroup.stat`, `cgroup.kill`, `cgroup.freeze` y
`cgroup.pressure` con el comportamiento previo: `subtree_control` acepta
tokens `+controlador`/`-controlador`, `procs`/`threads` validan PIDs contra los
hooks, `freeze` acepta `0`/`1`, `kill` acepta `1` y los atributos de solo
lectura devuelven `EROFS`.

### Atributos memory.*

Todos los nodos exponen los mismos archivos; los valores siguen un modelo de
laboratorio sin contabilidad:

| Archivo | Lectura por defecto | Escritura |
|---|---|---|
| `memory.current` | `0` | `EROFS` |
| `memory.max` | `max` | `max` o dígitos decimales; se guarda por nodo |
| `memory.high` | `max` | `max` o dígitos decimales |
| `memory.low` | `0` | `max` o dígitos decimales |
| `memory.min` | `0` | `max` o dígitos decimales |
| `memory.peak` | `0` | Cualquier escritura no vacía resetea el pico; vacía `EINVAL` |
| `memory.swap.current` | `0` | `EROFS` |
| `memory.swap.max` | `max` | `max` o dígitos decimales |
| `memory.stat` | Claves estándar a `0` | `EROFS` |
| `memory.events` | `low/high/max/oom/oom_kill/oom_group_kill/sock_throttled` a `0` | `EROFS` |
| `memory.oom.group` | `0` | `0` o `1`; otro valor `EINVAL` |

`memory.stat` publica las claves habituales (`anon`, `file`, `kernel`, `sock`,
`shmem`, `pgscan`, `nr_free_cma`, ...) con valor `0`. `memory.events` usa
contadores a `0`. `memory.peak` no puede crecer porque `memory.current` es
siempre `0`; la escritura solo valida el reset, como en el kernel real, donde
cualquier cadena no vacía reinicia el pico para el descriptor que escribe.

Los límites se guardan como `u64`; el token `max` se representa con
`u64::MAX` y al leer se vuelve a imprimir como `max`. `memory.low` y
`memory.min` son protecciones (default `0`); `memory.max`/`high` y
`memory.swap.max` son límites (default `max`). No hay jerarquía de límites, OOM
ni reclaim: escribir un límite inferior al uso actual no dispara nada.

### Atributos pids.*

| Archivo | Lectura | Escritura |
|---|---|---|
| `pids.current` | PIDs registrados en el nodo (deduplicados) | `EROFS` |
| `pids.max` | `max` por defecto | `max` o dígitos decimales |
| `pids.events` | `max 0` | `EROFS` |
| `pids.peak` | Máximo histórico de PIDs registrados | `EROFS` |

El modelo de PIDs es local al nodo y no hay notificación de salida de procesos:

- Una escritura en `cgroup.procs` valida cada PID (distinto de cero y aceptado
  por el hook `PidExists`) y luego lo inserta, ordenado y sin duplicados, en el
  nodo destino. La escritura es atómica: si un PID falla, no se registra
  ninguno.
- `cgroup.threads` comparte la validación pero no registra nada: los threads no
  cuentan como procesos.
- `pids.current` es el número de PIDs registrados en el propio nodo; no agrega
  descendientes. `pids.peak` guarda el mayor valor que alcanzó ese contador.
- `pids.max` se almacena pero no se aplica: se pueden registrar más PIDs que el
  límite, igual que el kernel permite `pids.current > pids.max` mediante
  migraciones, y `pids.events:max` permanece a `0`.
- No se notifica la salida de procesos ni se migran PIDs entre nodos. Las
  entradas viven hasta que el nodo se elimina con `rmdir`, que no comprueba los
  PIDs registrados y los descarta con el nodo.

`cgroup.events:populated` es coherente con ese estado: en nodos no raíz vale
`1` si el nodo o algún descendiente tiene PIDs registrados y `0` en caso
contrario. La raíz conserva el valor histórico de laboratorio `2` para no
romper a los consumidores existentes. `cgroup.procs` de lectura mantiene el
contrato previo: con hook devuelve el PID actual; sin hook, vacío. No lista los
PIDs registrados.

### Errores y hooks

- Límites: `EINVAL` si el texto no es `max` ni una secuencia no vacía de
  dígitos decimales, si desborda `u64` o si `memory.oom.group` no es `0`/`1`.
- PIDs: `EINVAL` para `0`, texto no numérico o PID rechazado por el hook.
- Escrituras en atributos de solo lectura: `EROFS`.
- `lookup` de un atributo inexistente: `NotFound`; `mkdir` de un nombre de
  atributo: `AlreadyExists`; `rmdir` de un atributo: `ENOTDIR`; `rmdir` de un
  directorio con hijos: `ENOTEMPTY`.
- `set_process_hooks(current_pid, pid_exists)` y `clear_process_hooks()`
  gestionan el estado global. Sin hooks, `cgroup.procs` lee vacío y cualquier
  PID distinto de cero es válido; con hooks, la lectura devuelve el PID actual
  y la escritura exige que `pid_exists` lo acepte.

Los tests de host cubren el inventario completo de atributos, lecturas por
defecto, escrituras válidas e inválidas, aislamiento de límites por nodo,
`EINVAL`/`EROFS`, PIDs deduplicados sin hooks, `populated` recursivo y el
contrato de hooks.

## 9. sysfs

`SysFs` publica un modelo de dispositivos sintético y de solo lectura. El árbol
completo se deriva del inventario fijo de `catalog.rs` y, para bloque, del
registro vivo de devtmpfs: un nombre registrado con
`register_block_device` cambia el `major:minor` y el tamaño que sysfs publica
sin remontar. No hay hotplug ni atributos mutables.

### Árbol e inodos

```text
/sys
├── class/{tty,block,net,input}/<device>/{dev,uevent,subsystem,...}
├── dev
│   ├── char/<major:minor>   -> ../../devices/virtual/<class>/<device>
│   └── block/<major:minor>  -> ../../devices/virtual/block/<device>
├── devices/virtual/{tty,block,net,input}/<device>/{...}
└── fs/cgroup
```

Los directorios `/sys/class/<class>/<device>` y
`/sys/devices/virtual/<class>/<device>` comparten el mismo inodo: son dos
vistas del mismo nodo, no dos objetos distintos. Cada clase reserva un rango
de inodos de ocho posiciones por dispositivo (directorio, `dev`, `uevent`,
`subsystem`, `size`, `ifindex`, `type` y `address`). Los enlaces de `/sys/dev`
usan un rango propio a partir de 1024; `/sys/dev`, `/sys/dev/char` y
`/sys/dev/block` usan 15, 16 y 17. La tabla de tests verifica que ningún inodo
se repite ni comparte valor con el objetivo del enlace.

`/sys/dev` es el mapa inverso que libudev usa en
`sd_device_new_from_devnum()`: dado `stat("/dev/ttyS0")` (`4:64`), abre
`/sys/dev/char/4:64`, sigue el enlace y obtiene
`/sys/devices/virtual/tty/ttyS0`. El destino es relativo
(`../../devices/...`), como en Linux, para que el enlace siga siendo válido
cuando el VFS camina un montaje o un chroot cuyo root lógico no es `/`. Sin
`/sys/dev`, `udevadm info /dev/ttyS0` y cualquier consumidor que parta del
`st_rdev` fallan con `ENOENT` aunque existan `/dev/ttyS0` y la vista de clase.

Los enlaces `subsystem` y los de `/sys/dev` son inodos `S_IFLNK | 0777` cuyo
payload genera `Node::read`; el `readlink` genérico del VFS los resuelve con
`size()` y una lectura. Los atributos son ficheros regulares `0444`; `size` de
bloque es un atributo adicional sólo en la vista `devices/virtual/block`.

### Contrato de atributos

| Clase | Atributos | Contenido |
|---|---|---|
| tty | `dev`, `uevent`, `subsystem` | `4:64\n`; `MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n`; enlace a `/sys/class/tty` |
| block | `dev`, `uevent`, `subsystem`, `size` | `dev`/`uevent` con el par vivo; `size` en sectores de 512 bytes |
| net | `uevent`, `subsystem`, `ifindex`, `type`, `address` | sin `dev`; `INTERFACE=eth0\n` |
| input | `dev`, `uevent`, `subsystem` | major 13 y `DEVNAME=input/event0` |

Cualquier mutación (`create`, `mkdir`, `unlink`, `rmdir`, `write`, `truncate`)
devuelve `EROFS`. Leer un directorio devuelve `EISDIR`; navegar dentro de un
atributo o de un enlace devuelve `ENOTDIR`; un `major:minor` que no pertenece
al inventario devuelve `ENOENT`. El registro de bloque puede colisionar en
teoría con un fallback del inventario; `readdir` deduplica por número y gana
el primer dispositivo en orden de clase.

### Consumidores: systemd 262 y udev

systemd crea unidades `.device` a partir de dos fuentes:

1. la enumeración de `/sys` y de la base de udev al arrancar;
2. los eventos `NETLINK_KOBJECT_UEVENT` (`ACTION=add`, `DEVPATH=...`).

El kernel reproduce el inventario actual cuando un socket se enlaza al grupo
kernel 1 (`kernel/src/net/uevent.rs`), con `DEVPATH` de la forma
`/devices/virtual/<class>/<name>`. Por eso el árbol de sysfs debe servir
exactamente esa ruta; las rutas reales de Linux
(`/sys/devices/platform/serial8250/tty/ttyS0`) no aplican al modelo de
laboratorio y el replay del net agent las desconoce. La ausencia de
`/sys/class/tty/ttyS0/device` y de `/sys/bus` es coherente con ese modelo: el
tty es virtual, no cuelga de un bus, y las reglas de udev para `ttyS0` no
necesitan padre (la regla que degrada `SYSTEMD_READY` exige
`DRIVERS=="serial8250"`, que no existe sin enlace `driver`).

Al abrir un dispositivo por syspath, libsystemd exige:

- que `DEVPATH` esté bajo `/sys` y que, bajo `/sys/devices/`, exista `uevent`;
- que `fstatfs` del descriptor sea `SYSFS_MAGIC` (salvo
  `SYSTEMD_DEVICE_VERIFY_SYSFS=0`);
- que `uevent` contenga `MAJOR`, `MINOR` y `DEVNAME`;
- que `subsystem` sea un enlace cuyo último componente sea la clase.

Estas cuatro condiciones se cumplen con el árbol actual más `/sys/dev`. La
carga de `uevent` no depende de que el atributo sea escribible; `udevadm
trigger` sí lo intenta, y en este driver recibe `EROFS`.

### Por qué `dev-ttyS0.device` resulta `unsupported` en F6

El fallo observado en `cache/f6/logs/f6-systemd-nocontainer-{final,debug3}.log`
no viene de los atributos de `ttyS0`. La cadena exacta en systemd 262 es:

1. `kernel/src/vfs.rs` monta `sysfs` con
   `mount_flags | MountFlags::RDONLY`, siempre, aunque el llamante no pase
   `MS_RDONLY`.
2. `fstatfs("/sys")` publica `ST_RDONLY`
   (`kernel/src/syscall/fs.rs::statfs_for_name`).
3. `path_is_read_only_fs("/sys")` devuelve verdadero y
   `udev_available()` (`src/shared/udev-util.c`) devuelve falso.
4. El vtable de `.device` usa `.supported = udev_available`
   (`src/core/device.c`), así que `unit_type_supported(UNIT_DEVICE)` es falso
   y `unit_start()` rechaza el job con `-EOPNOTSUPP`: de ahí
   `dev-ttyS0.device: ... result=unsupported` y
   `[UNSUPP] Starting of /dev/ttyS0 unsupported.`
5. La misma comprobación explica
   `systemd-udevd-kernel.socket: ConditionPathIsReadWrite=/sys failed.` y que
   udev no llegue a arrancar.

El cambio mínimo está fuera de `kernel-fs`: montar `sysfs` respetando los flags
del llamante en lugar de forzar `RDONLY`:

```rust
// kernel/src/vfs.rs, rama "sysfs"
mount_flags   // antes: mount_flags | MountFlags::RDONLY
```

El driver sigue devolviendo `EROFS` en todas las mutaciones y el VFS sigue
aplicando `RDONLY` cuando el montaje lo pide; sólo cambia el flag que ve
`fstatfs`. Linux monta sysfs read-write por la misma razón. El test
`kernel/src/vfs/tests.rs::mount_sysfs_exposes_class_tty_and_devpts_aliases_the_pty_layer`
afirma hoy `Some(MountFlags::RDONLY)` y debe pasar a comprobar que no está
`RDONLY` (o que el flag es el solicitado).

### Bloqueos posteriores (fuera de kernel-fs)

Con `/sys` en read-write, el device unit deja de ser `unsupported`, pero la
activación real requiere udev y el monitor de systemd. Hoy faltan tres piezas
ajenas a este crate:

- **Grupo netlink 2.** `kernel-net` sólo acepta el grupo kernel 1
  (`KOBJECT_UEVENT_GROUPS`); systemd abre su monitor con
  `MONITOR_GROUP_UDEV` (grupo 2) y `bind` devolvería `EINVAL`, mientras que el
  broadcast de udev a ese grupo devuelve `EPERM` porque `send_to` rechaza
  grupos no nulos.
- **Credenciales SCM y unicast.** `recvmsg` de netlink no entrega
  `SCM_CREDENTIALS` (`kernel/src/syscall/net.rs`);
  `sd_device_monitor_receive()` descarta todo datagrama sin credenciales. Esto
  afecta tanto a udevd recibiendo los `uevent` del kernel como a systemd
  recibiendo los eventos procesados de udev. Además, udevd reparte el trabajo
  entre manager y workers con envíos unicast (`nl_pid` no nulo, `nl_groups`
  cero) y `NetlinkSocket::send_to` sólo los valida y los descarta, así que el
  worker no llega a procesar el dispositivo.
- **Escritura de `uevent`.** `udevadm trigger --type=devices` escribe `add` en
  `/sys/.../uevent`; el atributo es `0444` y el driver devuelve `EROFS`.
  Mientras no exista un hook de escritura hacia `kernel/net`, el smoke debe
  apoyarse en el replay que ya ocurre al enlazar el socket kernel; el trigger
  aborta en el primer dispositivo.

Después de activar el device unit, el arranque del getty sigue dependiendo de
`prctl(PR_CAP_AMBIENT, ...)` y `clone3`, ya documentados en
`kernel-tests/docs/matriz-y-variables.md`.

Tampoco basta con el rootfs. systemd sólo habilita el monitor de udev si
`access("/run/udev/control", F_OK)` funciona o `dev_is_devtmpfs()` devuelve
verdadero. Esa función compara `statx(STATX_MNT_ID)` de `/dev` con el primer
campo de `/proc/self/mountinfo`; hoy `apply_statx_mount`
(`kernel/src/syscall/fs.rs`) publica `MountPoint::id()` (monotónico, nunca
reutilizado) mientras que `format_mountinfo`
(`kernel/src/proc_backend.rs`) publica `index + 1`. El `umount /mnt` y el
remontaje del script F6 desplazan ambos valores y la comprobación falla, así
que systemd crea el monitor con `MONITOR_GROUP_NONE` y registra
`The udev service seems not to be active, disabling the monitor.` aunque
`mountinfo` diga `- devtmpfs devtmpfs`. Hay que unificar el ID: emitir
`mount.id()` en `format_mountinfo` (con un parent/root coherente en las
columnas 2 y 3) o hacer que `statx` devuelva el índice de tabla. Es un cambio
pequeño fuera de este crate, pero sin él ningún evento de udev llega al
manager aunque netlink soporte el grupo 2. Precrear `/run/udev/control` en el
rootfs no es un sustituto estable: el socket unit de udevd necesita enlazar
ese path y un fichero previo provoca `EADDRINUSE`. Como ajuste de laboratorio,
evitar el `umount /mnt`/remontaje del script F6 mantiene los IDs alineados si
no hay otros desmontajes, pero es frágil; la corrección debe ir en mountinfo.

### Verificación

Host:

```bash
cargo test -p kernel-fs --offline
```

Los tests de `sysfs` cubren el árbol, los atributos, los enlaces
`/sys/dev/{char,block}` (tipo, modo, tamaño, payload, inodo distinto del
objetivo), la resolución de un enlace por el VFS, la unicidad de inodos y los
errores `EROFS`/`EISDIR`/`ENOTDIR`/`ENOENT`.

QEMU, en orden (sólo el operador del smoke):

1. Con el cambio de montaje, comprobar que arrancan
   `systemd-udevd-kernel.socket` y `systemd-udevd.service` y que
   `systemctl status dev-ttyS0.device` ya no dice `unsupported`.
2. `udevadm info -a /sys/class/tty/ttyS0` y `udevadm info /dev/ttyS0`: el
   segundo ejercita `/sys/dev/char/4:64` y la comprobación `SYSFS_MAGIC`.
3. Tras el soporte de credenciales y grupo 2, `udevadm monitor` debe mostrar
   el `add` de `ttyS0`; `systemctl show -p ActiveState dev-ttyS0.device` debe
   pasar a `active` y el job de `serial-getty@ttyS0.service` debe arrancar.
4. Buscar en el log `[UNSUPP]`/`Starting of /dev/ttyS0 unsupported`; no debe
   aparecer. `ConditionPathIsReadWrite=/sys` tampoco debe fallar.
