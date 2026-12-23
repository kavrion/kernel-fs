# kernel-fs — filesystems

Volver al [índice](../tecnica.md).

## 1. tmpfs

Cada nodo `TmpInode` guarda:

- `ino`, `parent` (`AtomicU64` para rename), `fs_id` y un `Arc<AtomicU64>` para
  asignar inodos hijos;
- `SpinLock<FileMeta>` con `mode`, `uid`, `gid`, `nlink`, `atime`, `mtime` y
  `ctime`;
- `SpinLock<NodeData>` con `File(TmpFile)` (longitud lógica más páginas de
  4 KiB en un `BTreeMap` asignadas solo al escribir), `Dir(BTreeMap<String, ...>)`,
  `Symlink(String)`, `Fifo` o `Device`;
- `SpinLock<BTreeMap<String, Arc<[u8]>>>` con los xattrs del inodo.

Los locks son por nodo, no globales. `readdir` devuelve `.` y `..` seguidos de
los hijos en orden determinista. Las lecturas de huecos sintetizan ceros y el
tamaño lógico máximo es `i64::MAX` (`EFBIG` por encima). `truncate`/`fallocate`
al crecer reservan solo la contabilidad lógica y no asignan heap hasta que se
escribe: `TmpFile` mantiene `len` separado de las páginas, `read_at` sintetiza
ceros en páginas ausentes y `write_at` asigna solo páginas nuevas de 4 KiB con
`try_reserve_exact`, sin exigir una asignación contigua del tamaño del fichero
(los temporales LTO de rustc escriben bloques de ~2 MiB en `/tmp`); un fallo de
asignación devuelve `NoMemory`. Así un `ftruncate(fd, 64 MiB)` de un memfd
(por ejemplo los anillos de PulseAudio) no consume 64 MiB de heap; las
páginas parciales se zeroan al truncar y el rango se poda en el `BTreeMap`. No hay
`unwrap` en código de kernel. Una FIFO no tiene buffer en el inodo: `read`/`write`/`truncate`
directos devuelven `ENXIO`/`EINVAL` porque la E/S la resuelve la capa de
descriptores del kernel.

### Opciones de montaje `mode=` y `size=`

`tmpfs/options.rs` parsea el `data` de `mount(2)`/`fsconfig` como lista
separada por comas (tokens vacíos ignorados):

- `mode=` acepta octal estricto (`0`–`7`, hasta `0o7777`; `0755`, `1777`);
  vacío, `mode` sin `=`, dígitos no octales, `0x…`, negativos o > `0o7777`
  devuelven `EINVAL`. Sin `mode=` la raíz usa `TMPFS_DEFAULT_ROOT_MODE =
  0o1777` (como Linux: `0777 | S_ISVTX`, necesario para `/dev/shm`); `root_permissions()` aplica el recorte `& 0o7777`.
- `size=` acepta dígitos decimales con sufijo binario opcional `K`/`M`/`G`
  (mayúscula o minúscula; `K=1024`, `M=1024²`, `G=1024³`) y sin sufijo bytes;
  vacío, negativos, sufijos desconocidos (`T`, `KB`), no dígitos o overflow
  devuelven `EINVAL`.
- Opciones desconocidas o flags sueltos (`nr_inodes=`, `ro`, ...) se ignoran;
  valores duplicados: gana el último. `TMPFS_UNLIMITED` (`u64::MAX`) representa
  sin límite.
- `Tmpfs::with_options`/`with_mount_data` construyen la instancia con opciones
  ya aplicadas; `apply_mount_options`/`apply_mount_data` aplican `mode` a la
  raíz y fijan el límite de tamaño, y `Tmpfs::mount_with_data` lo hace al
  montar desde el VFS.

La contabilidad (`TmpAccounting { used, limit }`) suma **solo los bytes vivos
de ficheros regulares** por su tamaño lógico (crecimientos por
`write`/`truncate`/`fallocate`, menos shrink y datos liberados al morir el
último `Arc` del inodo; hard links comparten el `Arc`), aunque el heap solo se
materialice al escribir. `write`/`truncate`/`fallocate` comprueban primero el tope
por fichero (`TMPFS_MAX_FILE_SIZE`, `EFBIG`) y después reservan el crecimiento;
si el límite `size=` se supera devuelve `ENOSPC` y no cambia los datos. Un
`size=0` rechaza cualquier crecimiento (`ENOSPC`) salvo escrituras de longitud
cero. `used_bytes()`/`size_limit()` exponen el estado; los metadatos y xattrs no
consumen este cupo.

`TmpInode` declara `cache_id = Some((fs_id, ino))` y `shared_writable = true`,
pero conserva `cache_sharable = false`. Los mapeos `MAP_SHARED` de ficheros
tmpfs (RO o RW) comparten las páginas pinneadas del page cache; el kernel
`kernel` hace el writeback al inodo en `munmap`, `exit`/`reset_slot` y `msync`,
recortando cada página al tamaño actual del fichero. `write`/`truncate` siguen
llamando `notify_modified`, que invalida el page cache saltando las páginas
pinneadas; por eso el writeback se ejecuta antes de soltar los pins y se
documentan los límites de coherencia con `write(2)`/`truncate(2)` concurrentes
en la documentación de `kernel` (`tecnica/03-memoria-y-page-cache.md`).

### Metadatos y enlaces

- **Metadatos**: `FileMeta::new` arranca con `uid = gid = 0`, `nlink = 1` y
  `atime`/`mtime`/`ctime` tomados del reloj de pared de `kernel-core`
  (`realtime_epoch` + `monotonic_nanos`, con segundos saturados a cero y
  nanosegundos en `0..1e9`). `metadata_for` los lee con los getters;
  `stat`/`statx` los reportan. `write` y `truncate` actualizan `mtime`/`ctime`;
  `create`/`mkdir`/`mknod`/`symlink` crean el hijo con la hora actual y
  refrescan `mtime`/`ctime` del padre; `unlink`/`rmdir`/`take_child`/`put_child`
  refrescan el padre. `add_link`/`drop_link` y `set_mode`/`set_owner` mueven
  `ctime`; `set_mode` conserva los bits de tipo y recorta a `0o7777`;
  `set_owner` fija uid/gid; `set_times` acepta `Option<Timespec>`, guarda los
  valores presentes y actualiza `ctime` con la hora actual si se pasó alguno.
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
| `S_IFREG` | `FileType::File` con `NodeData::File(TmpFile::new())`; fichero vacío y escribible |
| `S_IFIFO` | `FileType::Fifo` con `NodeData::Fifo`; sin buffer propio |
| `S_IFCHR` | `FileType::CharDevice` con `NodeData::Device(dev)`; emula `null`/`zero`/`full`/`random`/`urandom` |
| `S_IFBLK` | `FileType::BlockDevice` con `NodeData::Device(dev)` |
| `S_IFSOCK` | `FileType::Socket` con `NodeData::Socket` |
| otro (0, directorio, symlink) | `EINVAL`; no se crean nodos a medias |

Los permisos de `mode` se conservan (incluidos los bits de tipo); `dev` se
guarda como `dev_t` para char/block y `rdev()` lo expone. Un nombre existente
devuelve `EEXIST`, un nodo no directorio `ENOTDIR` y un nombre inválido el error
de `path::validate_name`. La FIFO aparece en `readdir` como `FileType::Fifo`;
`stat`/`statx` reportan `S_IFIFO` y su modo real. La E/S directa sobre el inodo
FIFO devuelve `ENXIO` (lectura/escritura) o `EINVAL` (truncado): el kernel
intercepta la apertura en `fd/fifo.rs` y comparte un `Pipe` por inodo, como se
describe en la documentación de `kernel`. Overlay hereda `NotSupported` para
`mknod`; ext4 implementa `mknod` en montajes RW para REG/FIFO/char/block/socket
y persiste `dev_t` en `i_block[0]` (`EROFS` en RO); tmpfs implementa todos esos
tipos en memoria.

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

`ProcFs` expone un árbol de solo lectura salvo los ficheros de control
validados, con contenido resuelto bajo demanda. El
crate `kernel` registra un `ProcBackend` object-safe (`set_backend`) que
suministra uptime, meminfo, mounts, ids de proceso, `ProcProcess` (estado,
cmdline, maps, exe, fds y los cinco conjuntos de capabilities del status),
`self_pid`, `readlink` y, de forma opcional, los nombres UTS
(`hostname`/`domainname` y sus setters `set_hostname`/`set_domainname` para
`/proc/sys/kernel/*`) y el rango ping (`ping_group_range`/
`set_ping_group_range` para `/proc/sys/net/ipv4/ping_group_range`). Los inodos
dinámicos consultan el backend en `read`/`readdir`/`lookup`, mientras que
`/proc/self` es un directorio alias resuelto al pid actual. Sin backend,
`/proc/sys/kernel/{hostname,domainname}` y
`/proc/sys/net/ipv4/ping_group_range` conservan el fallback estático
(`kavrion`/`(none)` y `0 2147483647`). `/proc/version` usa
`kernel_abi::identity::VERSION_LINE` (`Kavrion version 0.1.0-kavrion (Kavrion) #1
Kavrion 0.1.0`) y `/proc/sys/kernel/{ostype,osrelease,version}` usan las
constantes de identidad (`SYSNAME="Linux"`, `OS_RELEASE="0.1.0-kavrion"`,
`VERSION_SYSCTL="#1 Kavrion 0.1.0"`).

Archivos soportados: `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`,
`mounts`, `/proc/<pid>/{stat,status,cmdline,maps,exe,fd,fd/N,fdinfo,fdinfo/N,
ns/mnt,ns/uts,oom_score,oom_score_adj,loginuid,uid_map,limits}` y
`/proc/self/...`. `/proc/<pid>/status` emite tras `Threads:` las líneas
`CapInh:`, `CapPrm:`, `CapEff:`, `CapBnd:` y `CapAmb:` con 16 dígitos hex
minúsculas (el backend las rellena desde las credenciales del PID, con root
para el PID 1 sintético y ceros si no hay credenciales; nunca `u64::MAX`).
El directorio `/proc/<pid>/ns` se crea solo con backend y
solo lista `mnt` y `uts` si el PID existe; ambos nodos son symlinks
(`S_IFLNK | 0o777`) visibles en `lookup`/`readdir` que `kernel` resuelve como
enlaces mágicos `mnt:[id]`/`uts:[id]` en la resolución de paths y en `access`;
`procfs` no genera el payload (`read` devuelve `EINVAL`).
`fdinfo/N` es un fichero regular con `pos:`, `flags:`
(octal con prefijo 0), `mnt_id:`, `ino:` y, para pidfds, `Pid:\t<pid>`; el
backend rellena `ProcFdInfo` y procfs solo formatea. `loginuid` admite
escritura decimal/`-1` (más `truncate(0)`) y recuerda el último PID escritor;
`uid_map` sirve el texto exacto del namespace inicial
(`         0          0 4294967295\n`) y `limits` genera las 16 filas de
límites coherentes con `rlimit_for` (`RLIMIT_NOFILE = 512`, stack 8 MiB).
Un descriptor ausente en
`lookup` devuelve `NotFound` (`-ENOENT`); el backend devuelve `None` para un
fd cerrado y el nivel de descriptores conserva `-EBADF`. Si no hay backend, se
mantiene un árbol estático de fallback con el contenido anterior para no
romper el boot ni los tests.

`/proc/sys/net/ipv4/ping_group_range` es un fichero 0644 que lee y escribe
`"<low> <high>\n"` con ambos GIDs en `0..=0x7fffffff`; `low > high` es válido y
deniega todos los grupos sin `CAP_NET_RAW`. La escritura rechaza signos,
negativos, overflow, tokens no numéricos o un número de campos distinto de dos
con `EINVAL` y actualiza el rango efectivo mediante
`ProcBackend::set_ping_group_range` (el backend del kernel delega en
`kernel::net::icmp_socket`).

Limitaciones: `MemTotal` es una cota inferior del allocator, `PageTables` y
`Buffers` quedan a 0, `starttime` es 0, `fd/N` de fichero usa `file:[N]` y
`mounts` usa el nombre del driver como source. El backend del kernel hereda
cmdline/exe del padre en `fork`/`clone` antes del `execve` y poda entradas de
PIDs muertos de su tabla de comandos (256 slots). `fdinfo` de pipes, sockets y pidfds reporta el `mnt_id` del montaje
raíz porque esos objetos no tienen ruta montada propia; los ficheros usan la
ruta guardada al abrir, que puede quedar obsoleta tras un rename o un cambio de
montaje. El `ino` y el `Pid:` sí son reales.

## 3. devtmpfs

La raíz fija incluye enlaces simbólicos estándar `/dev/fd -> /proc/self/fd`
y `/dev/stdin|stdout|stderr -> /proc/self/fd/{0,1,2}`; son nodos estáticos del
árbol (no consumen la tabla de enlaces dinámicos como `/dev/log`).

`DevFs::mount` reconstruye en cada llamada un árbol fijo de once nodos de
carácter bajo un `DevDirectory` raíz (`S_IFDIR | 0o755`, inodo 1), más los
directorios estáticos `pts/` (`0o755`) y `shm/` (`0o1777`). Los dispositivos de
bloque, los nodos de carácter dinámicos y los symlinks no están en ese árbol
fijo: se resuelven desde registros globales independientes del montaje.

El driver se reparte en `src/devfs/mod.rs` (fachada, `DeviceMeta`, consola,
`DevFs` y re-exports), `src/devfs/nodes.rs` (árbol fijo, caracteres dinámicos,
`lookup`/`readdir` y mutaciones de directorio), `src/devfs/block.rs` (registro
global de bloque) y `src/devfs/links.rs` (tabla global de symlinks); los tests
viven en `src/devfs/tests.rs` y `src/devfs/tests/symlink.rs`.

| Nodo | Modo | `read` | `write` |
|---|---|---|---|
| `null` | `S_IFCHR \| 0o666` | 0 (`EOF`) | descarta, devuelve `len` |
| `zero` | `S_IFCHR \| 0o666` | rellena con ceros | descarta, devuelve `len` |
| `full` | `S_IFCHR \| 0o666` | rellena con ceros | `ENOSPC` |
| `random` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `urandom` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `console` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `tty` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `ttyS0` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `tty0` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `tty1` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `ptmx` | `S_IFCHR \| 0o666` | `ENXIO` (la apertura real la intercepta `kernel`) | `ENXIO` |

Cada nodo lleva su metadata en un `DeviceMeta` con `AtomicU32` para `mode`,
`uid` y `gid` (inicialmente `0:0`). `set_mode` conserva los bits de tipo
(`S_IFCHR`/`S_IFBLK`/`S_IFDIR`/`S_IFLNK`) y sustituye solo los permisos
`0o7777`; `set_owner` guarda uid/gid; `mode()`/`uid()`/`gid()` los leen sin
lock global. Los nodos fijos guardan su `DeviceMeta` en el propio `DevInode`;
los nodos de bloque la comparten a través de `BlockEntry`; los symlinks la
guardan en su `SymlinkInode`; los nodos y directorios dinámicos de caracteres
la conservan en los mapas `CHAR_META`/`CHAR_DIR_META`, que se limpian al
retirar el nodo y en `reset_char_devices`. Así `fchown`/`fchmod` sobre
`/dev/ttyS0` (y sobre cualquier nodo, symlink o directorio de devtmpfs)
funcionan y persisten entre `lookup`s; el resto de mutaciones sigue siendo de
solo lectura.

Cada `DevInode` guarda además `ino`, `DevKind` y un `AtomicU64` de estado
sembrado con `kernel_core::cpu::rdtsc() ^ ino`. El generador es xorshift64*:
**no es un CSPRNG** y solo sirve para datos de arranque que no deben repetirse
(`getrandom` sigue teniendo su propio camino). `size()` es siempre 0 y
`read`/`write` ignoran el offset.

`console`, `tty` y sus alias `tty0` (`major` 4, `minor` 0), `ttyS0` y `tty1`
delegan en dos function pointers globales instalados con
`set_console_io(write, read)`. La instalación es única: la segunda llamada
devuelve `AlreadyExists`. Sin callbacks ambas operaciones devuelven `ENXIO`.
El callback de lectura puede bloquear hasta el primer byte; el kernel lo
implementa sobre `serial_read` (COM1, polling y drenaje de lo disponible). Los
callbacks se copian fuera del `SpinLock` antes de invocarlos para no mantenerlo
durante una lectura bloqueante.

El directorio implementa `lookup`, `readdir` (`.`/`..` más los hijos en orden
determinista), `symlink`, `unlink` para symlinks y `rmdir` con validación de
tipo; `create`, `mkdir`, `truncate` y las operaciones de lectura/escritura
sobre directorios devuelven `NotSupported`. `unlink` de un nodo fijo, de bloque
o de carácter existente devuelve `NotSupported` (no se pueden retirar nodos del
árbol fijo ni de los registros globales por esta vía); `rmdir` devuelve
`ENOTDIR` para symlinks y nodos no directorio, `NotSupported` para directorios
existentes y `NotFound` si el nombre no existe.

Para login serie, `agetty` y `login` hacen `fchown(fd, 0, gid("tty")=5)` y
`fchmod(fd, 0600)` sobre `/dev/ttyS0`: ambos pasan por `DeviceMeta` y ya no
devuelven `NotSupported` (`ENOSYS`). Tests host en `devfs::tests` cubren nodos
fijos, directorios, bloque, caracteres dinámicos y symlinks, incluyendo la
conservación de los bits de tipo, la persistencia entre búsquedas y la
coherencia de nombres.

### Symlinks dinámicos

`DevDirectory::symlink(name, target)` implementa la creación de enlaces
simbólicos en devtmpfs (por ejemplo `/dev/log` ->
`/run/systemd/journal/dev-log`, que crea
`systemd-journald-dev-log.socket`):

- Valida el nombre con `path::validate_name` (`InvalidArgument` para vacío,
  `.`, `..`, `/` o NUL; `ENAMETOOLONG` si supera `NAME_MAX`) y el target
  (`InvalidArgument` si está vacío, contiene NUL o supera `MAX_PATH_LEN`).
- Comprueba colisiones contra los hijos fijos (`null`, `pts`, `shm`, ...), los
  nodos y directorios de caracteres dinámicos, los dispositivos de bloque en la
  raíz y la propia tabla de symlinks (incluidos nombres padre/hijo); cualquier
  colisión o duplicado devuelve `AlreadyExists`.
- Inserta un `SymlinkInode` en la tabla global
  `SYMLINKS: SpinLock<BTreeMap<String, Arc<SymlinkInode>>>` indexada por la ruta
  relativa a `/dev`, con inodo propio desde `0x2000_0000`, modo
  `S_IFLNK | 0o777` y `DeviceMeta` atómico. `size()` es la longitud del target y
  `read(offset, buf)` devuelve el payload (respetando offset y longitud), que es
  el contrato que usan el `readlink` genérico del VFS y el path walk;
  `write`/`truncate` devuelven `EINVAL`.
- `lookup` devuelve el inodo del enlace; el path walk del VFS sigue los
  symlinks intermedios y finales, resuelve cadenas hasta `MAX_SYMLINKS`
  (`ELOOP`), ancla los targets absolutos en la raíz lógica y mantiene el enlace
  final sin resolver en `resolve_nofollow`/`walk_mount_nofollow`
  (`O_NOFOLLOW`/`lstat`/`readlink`). Un enlace colgante da `NotFound` al
  seguirlo y sigue siendo legible con `nofollow`.
- `readdir` lista los symlinks directos como `FileType::Symlink`.
- Los registros de bloque y de caracteres consultan la tabla de symlinks al
  registrar (`conflicts_with_registration`): no se puede registrar un nodo de
  bloque o de carácter con un nombre ya reservado por un symlink ni anidar un
  nodo bajo un symlink. Al retirar el último nodo de un directorio dinámico
  (`unregister_char_device`/`reset_char_devices`) se podan los symlinks que
  vivían dentro; los de la raíz, `pts` y `shm` se conservan.
- `unlink(name)` elimina un symlink y devuelve `Ok`; sobre un nombre ausente da
  `NotFound` y sobre un nodo existente no-symlink da `NotSupported`. Para
  reemplazar un enlace hay que hacer `unlink` y después `symlink` (crear sobre un
  nombre existente da `AlreadyExists`). `rmdir` de un symlink da `ENOTDIR`.
- `reset_symlinks()` vacía la tabla y reinicia el contador de inodos; está
  pensado para tests host. El registro es global, como el de bloque y el de
  caracteres, de modo que todos los montajes de `DevFs` ven los mismos
  symlinks.

Con este soporte `symlinkat(2)` sobre `/dev` deja de devolver `ENOSYS`,
`readlinkat(2)` lee el target y el path walk sigue `/dev/log` hacia su destino
en `/run`. Tests específicos en `devfs::tests::symlink` cubren creación y
metadatos, lectura parcial, follow/nofollow y cadenas en el VFS, duplicados y
colisiones en ambos sentidos, validación de nombres y targets, poda en
directorios dinámicos, `unlink`/`rmdir` y `reset_symlinks`.

### Registro de dispositivos de bloque

`devfs/block.rs` mantiene `BLOCK_DEVICES: SpinLock<BTreeMap<String, BlockEntry>>` y un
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

`write` valida alineacion a 512 bytes y el limite `size_bytes`, y reenvia a
`crate::block::write_sectors` cuando el registro es escribible (`read_only ==
false` y el dispositivo acepta escrituras); con `read_only` verdadero devuelve
`EROFS`. `sync()` llama a `BlockDevice::flush()` y `truncate` devuelve `EROFS`.
Asi `/dev/vdaN` permite a `e2fsck` leer y reparar la particion desde el
invierno del kernel. El nombre
debe ser no vacío, de un solo componente (`/` y NUL prohibidos), distinto de `.`
y `..`, de como mucho 255 bytes (`NAME_MAX`) y no puede coincidir con `pts` ni
con los nodos fijos (`null`, `zero`, `full`, `random`, `urandom`, `console`,
`tty`, `ttyS0`, `tty1`, `ptmx`), con un nodo o directorio de caracteres vivo ni
con un symlink o un directorio implicado por symlinks. No hay major/minor
reales (`rdev` no se modela), ni eventos hotplug/`uevent`, ni un modelo de
dispositivos: el kernel publica `vda` y `vdaN` y el registro permanece de solo
lectura.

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
  `ext4_ro::Error::Io` (salvo `NoMemory`/`InvalidArgument`). Vive en
  `ext4_fs/device.rs` y posee la caché de bloques del montaje
  (`ext4_fs/block_cache.rs`): tabla LRU acotada de 512 entradas de 4 KiB (2 MiB),
  indexada por `offset / 4096`. Las lecturas de 4 KiB (o rangos mayores, que
  se trocean en bloques de 4 KiB) se sirven de la caché; un fallo carga el
  bloque pedido y hasta 8 bloques físicamente contiguos (32 KiB) en una sola
  petición de read-ahead, con reintento de un solo bloque si el rango se sale
  del dispositivo. Las lecturas más pequeñas (por ejemplo, 512 bytes de la
  tabla de inodos) comparten la misma entrada de 4 KiB. Las escrituras pequeñas
  (< 64 KiB) se aplican a las entradas de la caché y se marcan como sucias; en
  el `barrier()` de fin de operación se escriben juntas las entradas contiguas
  en una petición y se limpian, de modo que una mutación de ext4 hace
  exactamente un volcado coherente de sus bloques de metadata y datos
  (repetir las escrituras a un mismo bloque dentro de la operación no suma
  peticiones). Las escrituras >= 64 KiB van directas al dispositivo y reflejan
  sus bytes en las entradas cacheadas con `update_range` sin invalidarlas. Al
  leer un bloque ausente se carga desde el dispositivo; si una entrada sucia
  debe expulsarse por capacidad se vuelca antes. Con tamaños de bloque de
  dispositivo que no dividen 4 KiB o si falla una reserva, el adaptador
  reenvía la lectura directamente al `BlockDevice`; las lecturas alineadas de
  >= 64 KiB se reenvían sin pasar por la caché de metadatos (el page cache ya
  las retiene) y ext4 agrupa runs contiguos con
  `read_fs_blocks`/`write_fs_blocks`.
- `Ext4Fs::new(device)`: llama `ext4_ro::Ext4::mount`, valida el inodo raíz
  (`ino` 2), guarda el parser y el dispositivo dentro de
  `Arc<SpinLock<Ext4<Ext4Device>>>`, recuerda si el dispositivo es escribible
  y crea un `MountContext` compartido (`ext4_fs/inode.rs`) con el estado, la
  tabla de inodos (`ext4_fs/inode_cache.rs`), la caché de directorios
  (`dir_cache::DirCache::new`), `fs_id` y `writable`. `ext4_fs/meta.rs` contiene
  solo helpers puros para persistir metadatos (merge de modo conservando el
  tipo, conversión de tiempos a segundos, mapeo `dev_t` <-> campo ext4 y
  errores de xattr). La raíz recibe el `MountContext` y cada hijo lo clona en
  `Ext4Inode::from_inode`/`from_slot`; como las tablas están indexadas por `ino`,
  todos los `lookup`/`stat` del mismo inodo dentro del montaje ven el mismo
  `InodeSlot` y la misma caché de directorios.
- `ext4_fs/inode_cache.rs`: cada `Ext4Inode` guarda un `Arc<InodeSlot>` con el
  último `ext4_ro::Inode` parseado y su `size` en un `AtomicU64`. La tabla
  guarda `Weak<InodeSlot>`: los slots los poseen los handles vivos y las
  entradas de la caché de directorios; `release` retira la entrada débil cuando
  se suelta el último handle y `InodeSlot::ino()` devuelve el número on-disk.
  Un `lookup` nuevo actualiza el slot existente con el inodo on-disk; `write` y
  `truncate` reemplazan el slot con el inodo devuelto por `ext4-ro` (extents,
  tamaño y timestamps), de modo que todos los handles vivos del mismo inodo lo
  ven. Así `read` evita `filesystem.inode(ino)` y los metadatos
  (`mode`/`uid`/`gid`/`mtime`/`ctime`/`size`) salen del slot persistido.
- `ext4_fs/dir_cache.rs`: caché de entradas de directorio por montaje con
  presupuesto global de 16384 entradas y expulsión LRU por directorio. Cada
  entrada es `DirSlot::Ready(Arc<InodeSlot>)` o `DirSlot::Pending { ino }`;
  `lookup` devuelve `DirLookup::Hit(slot)`, `DirLookup::Pending(ino)` o
  `DirLookup::Absent` (o `None` si el directorio no está cacheado o es parcial).
  `readdir` guarda el listado completo con entradas `Pending` sin leer la tabla
  de inodos, y `lookup` materializa el `InodeSlot` solo al consultar ese
  nombre (`resolve`) o resuelve el componente con `ext4_ro::lookup(ino, name)`
  e inserta una entrada parcial (`insert_partial_entry`) que no responde
  ausencias. Un directorio mayor que el presupuesto no se cachea;
  `insert_entry`/`remove_entry` mantienen coherentes las altas y bajas, y
  `invalidate(dir_ino)` se usa en `rename` (padre origen y destino) y cuando
  una entrada excede el presupuesto. Guarda los mismos `Arc<InodeSlot>` que
  los handles, de modo que los cambios de metadatos siguen siendo coherentes.
- Efecto medido en VM: `os.stat /usr/bin/ls` pasa de 1.004 ms a 0.068 ms y
  `scandir+stat` de todo `/usr/bin` de 1365.6 ms a 186.7 ms (con la caché de
  directorios; ahora los listados grandes usan entradas perezosas y el bloque
  de tabla de inodos se reutiliza en `ext4-ro`).
- `ext4_fs/inode.rs` contiene `MountContext` y `Ext4Inode`; `ext4_fs/error.rs`
  concentra el mapeo de `ext4_ro::Error`, `WriteError` y errores de bloque a
  `KernelError`.

`Ext4Inode` guarda el `MountContext`, la ruta absoluta dentro del sistema de
ficheros (`/` es la raíz del montaje), `ino`, `FileType` y el `Arc<InodeSlot>`
con el inodo parseado y el tamaño atómico. `mode`, `uid`, `gid`, `atime` y
`mtime` salen del inodo on-disk del slot y se refrescan tras cada mutación
persistente. Las operaciones son:

| Operación | Implementación |
|---|---|
| `ino`/`mode`/`uid`/`gid`/`nlink`/`blocks`/`atime`/`mtime`/`ctime`/`size`/`file_type` | Valores del `InodeSlot` (segundos convertidos a `Timespec`); `size` sale del `AtomicU64` del slot; `nlink` y `blocks` del inodo on-disk; `rdev` decodifica `i_block[0]` en nodos char/block. |
| `lookup(name)` | Consulta `DirCache` (`Hit` devuelve el hijo, `Pending(ino)` lee solo ese inodo y guarda el slot, `Absent` da `NotFound`); si no está cacheado o la entrada es parcial, llama `ext4.lookup(ino, name)` (sin recorrer la ruta), inserta una entrada parcial y, en `NotFound`, rellena el listado completo con entradas `Pending`. |
| `readdir()` | `ext4.readdir_inode(ino)`, mapeo de `DirEntry`/`FileType` y siembra de `DirCache` con entradas `Pending` para acelerar los `lookup` posteriores. |
| `read(offset, buf)` | Toma una instantánea del `InodeSlot` (sin releer la tabla de inodos) y llama `ext4.read_at`; para symlinks, `ext4.readlink_ino(ino)`. |
| `write(offset, data)` | Escribe in-place con `ext4-ro::write_file_at`: lee-modifica solo los bloques límite, escribe los bloques completos por runs con `write_fs_blocks` (peticiones bulk), asigna únicamente huecos/cola nueva y reconstruye el mapa solo si cambian bloques o tamaño; actualiza el slot con el inodo resultante y notifica el page cache. |
| `create`/`mkdir`/`symlink`/`mknod` | `create_file_at`/`mkdir_at`/`symlink_at`/`mknod_at(self.ino, ...)` con `CreateOptions` (modo, uid/gid 0, timestamp real `epoch + uptime`); `assign_new_owner` completa uid/gid con `set_owner` persistente; actualizan una sola entrada de la `DirCache` padre. |
| `unlink`/`rmdir`/`rename` | `unlink_at`/`rmdir_at`/`rename_at` por inodo padre; `rename` valida `EXDEV` por `fs_id` e invalida la `DirCache` del padre origen y del destino; `unlink`/`rmdir` quitan la entrada del padre. |
| `symlink`/`hard_link` | `symlink_at` y `hardlink_at` con el inodo destino, refrescan el slot del inodo enlazado e insertan la entrada en la `DirCache` del padre. |
| `truncate(size)` | `set_len(ino, size, time)`, actualización del slot (tamaño/extents/tiempos) y notificación al page cache. |
| `set_mode(mode)` | Exige `require_writable()`; conserva `S_IFMT` y persiste `mode & 0o7777` y `ctime` con `set_inode_mode`. |
| `set_owner(uid, gid)` | Exige `require_writable()`; persiste `uid`/`gid`/`ctime` con `set_inode_owner`. |
| `set_times(atime, mtime)` | Exige `require_writable()`; persiste los `Some` con `set_inode_times`; `None` es `UTIME_OMIT`; `ctime` se actualiza con la hora actual. |
| `cache_id`/`cache_sharable`/`shared_writable` | `(fs_id, ino)`; compartible solo en montajes de solo lectura; `MAP_SHARED` escribible habilitado en montajes RW con writeback por `Inode::write`. |
| `sync`/`statfs` | `flush()` del dispositivo y contadores vivos del superbloque (bloques/inodos libres). |
| `mknod`/`take_child`/`put_child` | `mknod` crea FIFO/char/block/socket/regular y persiste `dev_t` en `i_block[0]`; `take_child`/`put_child` siguen en `NotSupported`. |
| `get_xattr`/`set_xattr`/`list_xattrs`/`remove_xattr` | xattrs persistentes en ibody o bloque externo, incluidos `trusted.*`, `security.capability` y ACLs `system.posix_acl_*`; errores xattr mapeados a `ENODATA`/`EOPNOTSUPP`/`ENOSPC`. |

Los metadatos se persisten en disco mediante `ext4-ro::Ext4::set_inode_*` y
`set_xattr`; el `InodeSlot` se actualiza con el inodo devuelto por cada
mutacion, de modo que todos los handles vivos del mismo inodo ven el cambio y
un remontaje lo conserva. `nlink` y `blocks` salen del inodo on-disk;
`security.capability` se guarda como xattr del inodo (el kernel mantiene la
tabla RAM como fallback para drivers que rechazan `security.*`).

Las rutas de mutación de metadata del kernel (`chmod`/`chown`/`set_times`, y
`utimensat`) pasan por `target_for_mutation`, que devuelve `EROFS` en montajes
`RDONLY` antes de llamar a `Inode::set_*`; las variantes por descriptor
(`fchmod`/`fchown`/`futimens`, incluido `fchmodat2` con `AT_EMPTY_PATH`) llaman
directamente al inodo, que vuelve a exigir `require_writable()` contra
`BlockDevice::is_writable`. El modo de `set_mode` conserva los bits de tipo y
mascara los permisos con `0o7777`; `set_owner` no altera el modo y `set_times`
acepta `None` como omisión (el kernel lo usa para `UTIME_OMIT`).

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

Limitaciones: sin journal replay (las imagenes con `INCOMPAT_RECOVER` o
estado sucio/error se rechazan con `EIO`) y sin consistencia transaccional
ante caidas; el orden datos->inodo/entrada y el barrier final por mutacion es
la garantia disponible. Los xattrs `EA_INODE` y los htree de profundidad > 0
se rechazan con `NotSupported`; los htree de profundidad 0 se convierten a
lineales de forma segura. Los nanosegundos de ext4 no se persisten (segundos).
Un solo dispositivo por montaje. La caché de
bloques es LRU de 512 entradas (2 MiB) por montaje con read-ahead de 32 KiB,
escritura diferida por barrera con coalescencia de bloques contiguos y bypass
directo en lecturas/escrituras grandes; la caché de inodos guarda
`Weak<InodeSlot>` y los slots los poseen los handles vivos y la caché de
directorios. La caché de directorios (`dir_cache.rs`) es por montaje, acotada
a 16384 entradas con LRU, usa entradas `Pending`/parciales y se invalida en
`rename`; no hay dentry cache global en el VFS, de modo que un `lookup`
cacheado no lee el directorio pero el path walk sigue resolviendo cada
componente. `ext4-ro` reutiliza el último bloque de tabla de inodos y omite
escrituras de inodo sin cambios; las mutaciones usan las APIs por inodo. Las lecturas de ficheros regulares por descriptor pasan además
por el page cache read-through de `kernel` (`fd_read`/`fd_pread` ->
`page_cache::read_page`), que es LRU de 6144 páginas (24 MiB, presupuesto
dinámico por RAM) con read-ahead de 512 KiB y se invalida con
`notify_modified` en `write`/`truncate`; `pread`/`read` de inodos sin
`cache_id` siguen el camino directo. Las escrituras offset usan
`ext4-ro::write_file_at` in-place (solo bloques tocados, runs contiguos en
peticiones bulk, mapa reconstruido solo al asignar bloques o cambiar tamaño).
Los cambios de `mode`/`owner`/`atime`/`mtime`/`nlink`/xattrs se persisten en
disco y sobreviven a remontajes; `write`/`truncate` actualizan `size`,
`i_blocks` y tiempos con la hora real (`realtime_epoch +
monotonic_nanos/1e9`). `fsync`/`fdatasync`/`syncfs`/`sync` llaman a
`Inode::sync()` y llegan al barrier del bloque; virtio-blk negocia
`VIRTIO_BLK_F_FLUSH` en las rutas legacy y moderna y envia
`VIRTIO_BLK_T_FLUSH`. El path walk del VFS no resuelve los symlinks on-disk al
recorrer componentes. El overlay es un driver independiente y no envuelve a
ext4.

### 5.3 vfat/FAT (`vfat/`)

`VFatFs` monta FAT12, FAT16 y FAT32 sobre cualquier `BlockDevice` de 512
bytes por sector (`repos/kernel-fs/src/vfat/{mod,dir,name,inode}.rs`):

- **Geometria**: lee el BPB (sectores por cluster, FATs, directorio raiz fijo
  o cluster raiz FAT32, FSInfo) y deduce el ancho FAT por numero de clusters
  (4096/65525). Valida tablas, firmas `0xAA55` y rangos.
- **Directorios**: parser de entradas de 32 bytes con LFN UTF-16LE, checksum
  de nombre corto, atributos `VOLUME_ID`/`DIRECTORY`/`READ_ONLY`, fechas DOS
  convertidas a Unix; nombres cortos 8.3 unicos con cola `~N` y LFN siempre
  que haga falta. Insercion en huecos/`0xE5`, crecimiento de directorios por
  clusters (salvo raiz fija FAT12/16), borrado y rename nativo (mismo y otro
  directorio, reemplazo de destino, actualizacion de `..` y rechazo de mover
  un directorio dentro de si mismo).
- **Datos**: cadenas de clusters en FAT12 (nibbles), FAT16 y FAT32 (28 bits
  preservando los 4 altos), actualizacion de todas las copias FAT, reserva con
  hint y liberacion, zero-fill de clusters nuevos y de huecos, `write`/`truncate`
  con `EFBIG` a 4 GiB-1 y actualizacion de la entrada de directorio.
- **Persistencia**: escrituras directas por sector, `flush()` actualiza el
  sector FSInfo de FAT32 (free count/next free) y llama al barrier del
  dispositivo; `statfs` recorre la FAT para contar clusters libres. `mount(2)`
  acepta `vfat`/`msdos`/`fat` con fuente `/dev/...` y valida `RDONLY` contra
  `BlockDevice::is_writable` (`EROFS`).
- **Inodos**: `ino` se deriva del offset absoluto de la entrada; `mode`
  refleja el atributo `READ_ONLY` (`0444`/`0644` o `0555`/`0755`); `uid`/`gid`
  son 0 salvo `set_owner`/`set_mode` en memoria del handle; no hay symlinks,
  hard links ni nodos char/block (FAT no los modela). `cache_id` es `None`
  (lectura/escritura directa por cluster), `filesystem_id` es `fs_id`.
- **Pruebas**: `vfat/tests.rs` ejecuta `mkfs.vfat -F 12/16/32`, crea/renombra/
  trunca/borra ficheros y directorios con LFN, verifica con `mcopy`/`mdir`,
  remonta la imagen y ejecuta `fsck.vfat -n`; tambien lee arboles creados con
  mtools. `kernel` prueba el montaje por `mount(2)` en
  `syscall/fs/tests.rs`.

Limitaciones: FAT12/16/32 con 512 bytes por sector; sin exFAT/NTFS; sin
timestamps de nanosegundos ni owner persistente; rename de directorios no
actualiza handles abiertos al nombre antiguo; sin `fallocate` real (el default
extiende via `truncate`).

## 6. btrfs

Superbloque de 200 bytes (prefijo de los 4096 on-disk), magic `_BHRfS_M` en el
offset 64. `probe(image)` lo lee en el offset `0x10000`. El btrfs real queda
fuera del MVP (igual que LUKS): solo se valida el superbloque. `validate` exige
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

## 7.1 devpts (`devpts.rs`)

`DevPtsFs` es la vista mínima de `devpts` sobre la capa PTY nativa del kernel
(`kernel/src/pty.rs` intercepta `/dev/ptmx` y `/dev/pts/N` antes del VFS). El
árbol público es `/dev/pts` (directorio `0o755`), `ptmx` estático
(`S_IFCHR`, `5:2`, `0o666`) y los esclavos `N` (`S_IFCHR`, `136:N`, `0o620`)
creados al vuelo por la capa PTY. `SlaveMeta` guarda `mode`, `uid` y `gid`
mutables por número de esclavo; `read`/`write` sobre los nodos sintéticos
devuelven `ENXIO` y `create`/`mkdir`/`unlink`/`rmdir`/`truncate` devuelven
`EROFS`, mientras que `set_mode`/`set_owner` de esclavos se aceptan y
`reset_slave_metadata` restaura la metadata al liberar el par PTY. No hay
`statfs`/`sync` reales ni nodos de bloque.

## 7.2 procfs: credenciales, login y OOM

`/proc/<pid>/oom_score` y `/proc/<pid>/oom_score_adj` existen para el backend
real y el fallback: se leen como `0\n` y `oom_score_adj` acepta escrituras
entre -1000 y 1000 (el valor no se persiste todavía). Para el login serie se
añadieron tres nodos sintéticos que no dependen del snapshot `ProcProcess`:

- `/proc/<pid>/loginuid`: lectura `4294967295` (sin newline) si no está fijado;
  escritura decimal de un `u32`, `-1`/`4294967295` para limpiar y
  `truncate(0)` permitido; guarda el último PID escritor y otro PID lee el
  valor sin fijar. Es el contrato que necesita `pam_loginuid` (lee, hace
  `lseek(0)`, `ftruncate(0)` y escribe el uid).
- `/proc/<pid>/uid_map`: texto exacto del namespace inicial usado por
  `pam_loginuid` para detectar si está en un user namespace.
- `/proc/<pid>/limits`: cabecera Linux y 16 filas con los valores de
  `rlimit_for` (`Max open files 512`, `Max stack size 8388608`, CPU/core/etc a
  0, address/data/processes `unlimited`), leído por `pam_limits`.

`/proc/<pid>/status` incluye los cinco conjuntos de capabilities que necesita
`systemd` 262 (`pidref_get_capability()`): `CapInh`, `CapPrm`, `CapEff`,
`CapBnd` y `CapAmb`, en hex de 16 dígitos y sin `u64::MAX`. El fichero
`/proc/sys/net/ipv4/ping_group_range` (0644) forma parte de `proc_sys` y su
escritura actualiza el rango efectivo de sockets ping `SOCK_DGRAM`.

El montaje de `proc` ya no fuerza `RDONLY`; el resto de nodos rechazan la
escritura con `EROFS`.

## 8. cgroup2

El driver `Cgroup2Fs` publica una jerarquía unificada de cgroup v2 en memoria.
`Cgroup2Mount` permite conservar un árbol con `root()`/`handle(path)` y
`CgroupHandle` expone `path()`, `ino()`, `lookup()`, `cpu_times()`,
`add_cpu_usage(ns)` y `add_cpu_time(usage_ns, user_ns, system_ns)`; los handles
sobreviven a `rmdir` y devuelven `NotFound` al tocar un nodo eliminado.

**Eventos.** `set_event_hook(hook)` instala `CgroupEventHook = fn(&CgroupEvent)`;
`CgroupEvent { path, ino, kind }` usa `CgroupEventKind::{Populated, Frozen,
Removed}` y el `path` relativo a la raíz (`/`, `/a/b`), con el mismo `ino`
sintético que el directorio. Los eventos se recogen bajo el lock del árbol y se
emiten después de soltarlo (el hook puede leer atributos o reentrar); `rmdir`
sigue el orden: desengancha del padre, emite `Removed` mientras el estado del
nodo aún existe, libera el nodo y después emite los `Populated` del padre.
`populated` es recursivo en nodos no raíz y la raíz conserva el valor histórico
2; una escritura duplicada no emite evento. `cgroup.threads` puebla el cgroup
sin contar en `pids.current` (que solo cuenta `cgroup.procs`), y `pids.events`
es estable (`max 0\n`).

**CPU.** `cpu.stat` informa `usage_usec`, `user_usec` y `system_usec` desde los
contadores del nodo (`CpuTimes`, saturantes) o, si `set_cpu_stat_hook` devuelve
`Some(CpuTimes)`, desde el hook sin lock; `cpu.max` usa `max <period>` con
periodo por defecto 100000 µs y acepta periodo 1000..=1 000 000; `cpu.weight`
acepta 1..=10 000 y por defecto es 100. Los límites se guardan pero no se
aplican (no hay scheduler ni contabilidad real).
Cada `mount` crea un árbol vacío con raíz en el inodo 1; `mkdir` y `rmdir`
crean y retiran nodos, y cada directorio expone los atributos estándar. Los
directorios nuevos heredan el modo de `mkdir` (`0755` por defecto), los
atributos `0644`; `set_owner`/`set_mode` guardan uid/gid/permisos por nodo y
por atributo (los atributos siguen al dueño del directorio hasta un `chown`
explícito), lo que permite la delegación de systemd (`cg_set_access`) y que el
gestor de usuario cree `init.scope` y escriba `cgroup.procs`. Los inodos de
atributo son sintéticos (`ATTR_INO_BASE + índice * 32 + atributo`). No hay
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

### Atributos cpu.*

| Archivo | Lectura | Escritura |
|---|---|---|
| `cpu.max` | `max 100000` por defecto | `max <period>` o `<quota> <period>`; periodo 1000..=1 000 000 µs; formato inválido `EINVAL` |
| `cpu.weight` | `100` por defecto | 1..=10 000; otro `EINVAL` |
| `cpu.stat` | `usage_usec`, `user_usec`, `system_usec` del nodo o del hook | `EROFS` |

Los valores son contadores de laboratorio (nanosegundos monótonos saturantes
convertidos a microsegundos); no hay scheduler ni cuota aplicada.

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

El modelo de PIDs registra migraciones por nodo y filtra procesos muertos al leer:

- Una escritura en `cgroup.procs` valida cada PID (distinto de cero y aceptado
  por el hook `PidExists`) y lo migra al nodo destino: lo inserta ordenado y sin
  duplicados y lo retira de cualquier otro nodo. La escritura es atómica: si un
  PID falla, no se registra ninguno. `cgroup.threads` hace lo mismo con los TIDs
  en la lista de hilos.
- `cgroup.procs`/`cgroup.threads` de lectura listan las entradas del nodo
  filtrando las que el hook `PidExists` da por muertas (el kernel excluye
  zombis/muertos), de modo que systemd deja de ver "procesos restantes" falsos.
- `cgroup.events:populated` cuenta PIDs/hilos vivos del nodo y sus
  descendientes; cuando el proceso sale o queda zombi `populated` vuelve a `0` y
  systemd puede completar el stop de la unidad. `frozen` refleja `cgroup.freeze`.
- `pids.current` filtra PIDs vivos del propio nodo; `pids.peak` conserva el
  máximo histórico; `pids.events` publica `max 0\n`.
- `pids.max` se almacena pero no se aplica (`pids.current > pids.max` es
  posible vía migraciones).
- El hook `PidCgroupHook(pid, path)` avisa de cada migración para que `kernel`
  actualice `/proc/<pid>/cgroup` (`0::<ruta>`); las entradas sin escritura
  explícita heredan la ruta del `ppid` en `proc_backend`.

`cgroup.events:populated` es coherente con ese estado: en nodos no raíz vale
`1` si el nodo o algún descendiente tiene PIDs o hilos vivos y `0` en caso
contrario. Los cambios de `populated` y `frozen` avisan al hook
`CgroupEventHook` fuera del lock del árbol; la raíz conserva el valor histórico
de laboratorio `2` y no emite eventos de población.

### Errores y hooks

- Límites: `EINVAL` si el texto no es `max` ni una secuencia no vacía de
  dígitos decimales, si desborda `u64` o si `memory.oom.group` no es `0`/`1`.
- PIDs: `EINVAL` para `0`, texto no numérico o PID rechazado por el hook.
- Escrituras en atributos de solo lectura: `EROFS`.
- `lookup` de un atributo inexistente: `NotFound`; `mkdir` de un nombre de
  atributo: `AlreadyExists`; `rmdir` de un atributo: `ENOTDIR`; `rmdir` de un
  directorio con hijos: `ENOTEMPTY`.
- `set_process_hooks(current_pid, pid_exists)` y `clear_process_hooks()`
  gestionan el estado global. Sin hooks, toda entrada registrada se considera
  viva y cualquier PID distinto de cero es válido; con hooks, escritura y
  lectura exigen que `pid_exists` acepte el PID. `set_pid_cgroup_hook`/
  `clear_pid_cgroup_hook` notifican migraciones a `/proc/<pid>/cgroup`.
- `set_event_hook`/`clear_event_hook` (eventos `Populated`/`Frozen`/`Removed`)
  y `set_cpu_stat_hook`/`clear_cpu_stat_hook` (override de `cpu.stat`) son
  opcionales; sin hook de eventos no se notifica a inotify y sin hook de CPU se
  usan los contadores del nodo. `kernel` registra el hook de eventos al montar
  `cgroup2` y encola `IN_MODIFY` sobre `cgroup.events` (los `Removed` los emite
  el VFS con `rmdir`).

Los tests de host (`tests/{attributes,memory,pids,tree,events,cpu}.rs`, 26 en
total) cubren el inventario completo de atributos, lecturas por defecto,
escrituras válidas e inválidas, aislamiento de límites por nodo,
`EINVAL`/`EROFS`, PIDs y hilos deduplicados sin hooks, `populated` recursivo y filtrado de vivos, migración de PIDs, ownership/delegación,
transiciones `populated`/`frozen` con hook sin locks, orden de `rmdir`
(`Removed` antes de soltar el estado, `Populated` del padre después), `pids.events`
estable, `cpu.stat`/`cpu.max`/`cpu.weight`, contadores `CgroupHandle` saturantes
y override por `CpuStatHook`.

## 9. sysfs

`SysFs` publica un modelo de dispositivos sintético para el laboratorio de
systemd/udev. El árbol se deriva de `catalog.rs`, del registro vivo de devtmpfs
para bloque y de los hooks `set_input_devices_hook`/`set_net_devices_hook` para
input y net (con fallback de laboratorio): un nombre registrado con
`register_block_device` cambia el `major:minor` y el tamaño que sysfs publica
sin remontar, y el registro de evdev/interfaces se refleja en cada
`lookup`/`readdir`. No hay modelo de buses ni hotplug físico; el único atributo
escribible es `uevent`, que valida la acción y llama al hook de re-emisión del
kernel.

### Árbol e inodos

```text
/sys
├── bus/virtio
├── class/{tty,block,net,input,tpm,drm}/<device> -> ../../devices/virtual/<class>/<device>
├── dev
│   ├── char/<major:minor>   -> ../../devices/virtual/<class>/<device>
│   └── block/<major:minor>  -> ../../devices/virtual/block/<device>
├── devices/virtual/{tty,block,net,input,tpm,drm}/<device>/{dev,uevent,subsystem,...}
│   └── drm/<device>/device/{subsystem,uevent,vendor,device,revision,subsystem_vendor,subsystem_device}
└── fs/cgroup
```

Los directorios canónicos son los de `/sys/devices/virtual/<class>/<device>` y
son los dueños de los inodos de atributos. `/sys/class/<class>/<device>` es un
symlink con payload relativo `../../devices/virtual/<class>/<device>`, igual que
en Linux. Esto hace que libudev pueda canonicalizar la enumeración de
`/sys/class` y el `DEVPATH` del replay netlink a la misma ruta
`/sys/devices/virtual/...`, y evita que `sd_device_get_parent()` acepte
`/sys/class/<class>` como si fuera un dispositivo padre. En el modelo virtual,
`/sys/devices/virtual/<class>` no tiene `uevent`, así que el walk de padres
termina en `ENOENT` como en Linux; un `tty` virtual no publica `device` ni
`driver` y la regla de udev que degrada `SYSTEMD_READY` solo se aplica si
`DRIVERS=="serial8250"`.

Cada clase reserva un rango de inodos por dispositivo: ocho posiciones para
tty/block/input/tpm/drm (directorio, `dev`, `uevent`, `subsystem`, `size`,
`ifindex`, `type` y `address`; `size` se publica en todos los block y queda
visible a través del symlink de clase) y dieciséis para `net`, que publica
catorce atributos (`uevent`, `subsystem`, `iflink`, `ifindex`, `type`,
`address`, `addr_len`, `addr_assign_type`, `dev_id`, `flags`, `mtu`,
`operstate`, `carrier` y `speed`). Input reserva además 64 inodos por nodo en
1024..1535 para `capabilities/` (ocho bitmaps) e `id/` (cuatro enteros), y los
nodos DRM añaden un directorio padre `device/` con inodos propios desde 1536
(paso 64 por dispositivo); `/sys/bus`/`/sys/bus/virtio` usan 22 y 23. Los symlinks de clase usan un rango
propio en 2048..2367 (`CLASS_LINK_INO_BASE = 2048`, paso 64 por clase) y los
enlaces `/sys/dev` su rango desde 4096 (`DEV_LINK_INO_BASE`, paso 128 por
clase). `/sys/dev`, `/sys/dev/char`, `/sys/dev/block` usan 15, 16 y 17. El test
de inodos recorre el árbol completo y verifica que ningún inodo se repite y que
cada symlink tiene un inodo distinto del directorio canónico al que apunta.

`/sys/dev` es el mapa inverso que libudev usa en
`sd_device_new_from_devnum()`: dado `stat("/dev/ttyS0")` (`4:64`), abre
`/sys/dev/char/4:64`, sigue el enlace y obtiene
`/sys/devices/virtual/tty/ttyS0`. El destino es relativo
(`../../devices/...`), como en Linux, para que el enlace siga siendo válido
cuando el VFS camina un montaje o un chroot cuyo root lógico no es `/`. Sin
`/sys/dev`, `udevadm info /dev/ttyS0` y cualquier consumidor que parta del
`st_rdev` fallan con `ENOENT` aunque existan `/dev/ttyS0` y la vista de clase.

Los enlaces `subsystem`, `/sys/dev/*` y `/sys/class/*` son inodos
`S_IFLNK | 0777` cuyo payload genera `Node::read`; el `readlink` genérico del
VFS los resuelve con `size()` y una lectura. Los atributos de solo lectura son
ficheros regulares `0444` y `uevent` es `0644`.

### Contrato de atributos

| Clase | Atributos | Contenido |
|---|---|---|
| tty | `dev`, `uevent`, `subsystem` | `4:64\n`; `MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n`; enlace a `/sys/class/tty` |
| block | `dev`, `uevent`, `subsystem`, `size` | `dev`/`uevent` con el par vivo; `size` en sectores de 512 bytes |
| net | `uevent`, `subsystem`, `ifindex`, `iflink`, `type`, `addr_len`, `addr_assign_type`, `dev_id`, `flags`, `mtu`, `address`, `operstate`, `carrier`, `speed` (opcional) | sin `dev`; `flags` en hex (`0x...`), `speed` solo si el enlace la reporta; `lo` (ifindex 1, tipo 772, MTU 65536, flags `0x49`, operstate `unknown`, sin `speed`) y `eth0` (ifindex 2, tipo 1, MTU 1500, flags `0x43`, operstate `up`, `speed=10000`); `uevent` con `INTERFACE=<nombre>\nIFINDEX=<n>\n` |
| input | `dev`, `uevent`, `subsystem`, `name`, `phys`, `uniq`, `properties`, `capabilities/{ev,key,rel,abs,msc,sw,led,snd}`, `id/{bustype,vendor,product,version}` | `event0..eventN` (major 13, minor `64+N`), bitmaps de 64 bits (key de 12 palabras, orden Linux de mayor a menor), ids en hex de 4 dígitos, `NAME="<name>"` en `uevent` |
| tpm | `dev`, `uevent`, `subsystem`, `tpm_version_major` | `10:224\n`; `MAJOR=10\nMINOR=224\nDEVNAME=tpm0\n`; `2\n`; enlace a `/sys/class/tpm` |
| drm | `dev`, `uevent`, `subsystem`, `device/` | `card0` (`226:0`) y `renderD128` (`226:128`); el padre `device/` expone `subsystem` -> `../../../../../bus/virtio` (basename `virtio`), `uevent` `PCI_SLOT_NAME=0000:00:01.0\n`, `vendor=0x1af4\n`, `device=0x1050\n`, `revision=0x01\n`, `subsystem_vendor=0x1af4\n` y `subsystem_device=0x0001\n` |

En el modelo actual la clase `tpm` publica `tpm0` con `dev=10:224`,
`uevent` canónico, `subsystem` y `tpm_version_major=2` de solo lectura, más el
symlink `/sys/dev/char/10:224` y `/sys/devices/virtual/tpm/tpm0`. El nodo
`/dev/tpm0` solo aparece cuando `kernel` llama a
`DevFs::register_tpm_device` tras un probe TPM2 correcto. La clase `net`
consulta `NetDevicesHook` en cada operación: `kernel/src/net/uevent.rs`
registra `sysfs_net_devices()`, que traduce el snapshot de
`kernel_net::netlink::route_snapshot()` (MAC real, MTU, flags, `operstate`,
tipo ARPHRD y `speed` para interfaces no loopback) a `NetDeviceInfo`; sin hook
se usa el fallback `lo`/`eth0`. La clase `input` consulta el
`InputDevicesHook` que registra `kernel/src/input.rs` al inicializar el driver
(hasta ocho nodos `event0..event7` con la información real de `InputInfo`);
sin hook se publica el fallback de laboratorio `event0` (teclado) y `event1`
(puntero). El snapshot `NETLINK_KOBJECT_UEVENT` del kernel incluye las
interfaces y los evdev registrados con `INTERFACE`/`IFINDEX` y
`MAJOR`/`MINOR`/`DEVNAME`. La clase `tty` publica los cinco nodos del replay de
`kernel/src/net/uevent.rs`: `console` (5:1), `ptmx` (5:2), `tty` (5:0),
`tty1` (4:1) y `ttyS0` (4:64); `tty0` no se publica en sysfs (solo existe como
alias en devtmpfs). Para cada uno, el `DEVPATH` del replay
`/devices/virtual/tty/<name>` coincide con el directorio canónico
`/sys/devices/virtual/tty/<name>`, su symlink `/sys/class/tty/<name>` resuelve
al mismo inodo y `/sys/dev/char/MAJOR:MINOR` apunta también allí. `ttyS0`
publica `dev=4:64`, `uevent` con `MAJOR=4`, `MINOR=64` y `DEVNAME=ttyS0`, y
`subsystem` enlazando a `/sys/class/tty`; `device` y `driver` devuelven `ENOENT`
de forma deliberada, igual que en un tty virtual de Linux. `udevadm info -a
/sys/class/tty/ttyS0` resuelve el conjunto completo. La clase `drm` publica
`card0` y `renderD128`; cada uno añade un directorio sintético `device/` que
modela su función virtio-pci padre, con `subsystem` enlazado relativamente a
`/sys/bus/virtio`, `uevent` con `PCI_SLOT_NAME=0000:00:01.0` y los atributos
`vendor`, `device`, `revision`, `subsystem_vendor` y `subsystem_device` que lee
libdrm en `drmGetDevice2()`/`drmParsePciDeviceInfo()`. `<device>` cuelga de
`/sys/dev/char/226:{0,128}/device` y de `/sys/class/drm/<device>/device`,
resolviendo al mismo nodo que `/sys/devices/virtual/drm/<device>/device`.

### Escritura de `uevent` y hook de re-emisión

`uevent` es un atributo regular `0644`. `SysNode::write` valida el buffer como
lo hace `kobject_synth_uevent()`:

- acepta una acción exacta en minúsculas: `add`, `remove`, `change`, `move`,
  `online`, `offline`, `bind` o `unbind`;
- admite un único `\n` o `\0` final; rechaza NUL embebidos, caracteres de
  control, texto no UTF-8 y acciones desconocidas con `EINVAL`;
- si hay espacio tras la acción, exige un UUID `8-4-4-4-12` hexadecimal y, si
  continúa, argumentos `KEY=VALUE` con bytes alfanuméricos o `_ - . :`;
- una escritura válida devuelve `data.len()` sin modificar el contenido legible
  de `uevent`; `truncate` se acepta como no-op en `uevent` (kernfs ignora
  `O_TRUNC` en ficheros de control), mientras el resto de atributos devuelven
  `EROFS` en `write` y `truncate`.

Tras validar, `uevent.rs` construye un `Uevent` y llama al hook global si está
registrado:

```rust
pub struct Uevent<'a> {
    pub action: UeventAction,
    pub devpath: &'a str,       // "/devices/virtual/tty/ttyS0"
    pub subsystem: &'a str,     // "tty"
    pub devname: &'a str,       // "ttyS0" o "input/event0"
    pub major: Option<u32>,
    pub minor: Option<u32>,
    pub ifindex: Option<u32>,   // Some(n) en net; el kernel emite IFINDEX
    pub uuid: Option<&'a str>,
}

pub type UeventHook = fn(&Uevent<'_>);
pub fn set_uevent_hook(hook: UeventHook);
pub fn clear_uevent_hook();
```

El hook es un puntero a función sin capturas, protegido por un `SpinLock`; se
copia fuera del lock antes de invocarlo. Sin hook, la escritura sigue
devolviendo éxito y no emite nada. El kernel lo registra en
`kernel/src/net/uevent.rs::init()` con
`kernel_fs::sysfs::set_uevent_hook(on_sysfs_uevent)` al inicializar net y de
forma perezosa al crear el primer socket `KOBJECT_UEVENT`; el callback formatea
`ACTION`/`DEVPATH`/`SUBSYSTEM`/`DEVNAME`/`MAJOR`/`MINOR`/`SYNTH_UUID`/`SEQNUM`
y llama a `kernel_net::netlink::broadcast_uevent` (grupo kernel 1) sin bloquear
ni reentrar en sysfs; en interfaces de red el payload sintético incluye
`INTERFACE` e `IFINDEX` (necesario para `net_driver`/`net_id` de udev). El
coldplug sigue apoyándose además en el replay del inventario al enlazar el
socket kernel.

### Consumidores: systemd 262, udev y `path_is_mount_point`

systemd crea unidades `.device` a partir de dos fuentes:

1. la enumeración de `/sys` y de la base de udev al arrancar;
2. los eventos `NETLINK_KOBJECT_UEVENT` (`ACTION=add`, `DEVPATH=...`).

El kernel reproduce el inventario actual cuando un socket se enlaza al grupo
kernel 1 (`kernel/src/net/uevent.rs`), con `DEVPATH` de la forma
`/devices/virtual/<class>/<name>`. Con los symlinks de clase, la enumeración de
`/sys/class/<class>/<name>` resuelve a la misma ruta canónica, de modo que
systemd no ve dos syspaths para el mismo dispositivo.

Al abrir un dispositivo por syspath, libsystemd exige:

- que `DEVPATH` esté bajo `/sys` y que, bajo `/sys/devices/`, exista `uevent`;
- que `fstatfs` del descriptor sea `SYSFS_MAGIC` (salvo
  `SYSTEMD_DEVICE_VERIFY_SYSFS=0`);
- que `uevent` contenga `MAJOR`, `MINOR` y `DEVNAME`;
- que `subsystem` sea un enlace cuyo último componente sea la clase.

Estas cuatro condiciones se cumplen con el árbol actual más `/sys/dev` y
`/sys/class`. La carga de `uevent` es de lectura; `udevadm trigger` y
`sd_device_trigger_with_uuid()` escriben en cambio `add <uuid>` o `change` y
ahora reciben éxito.

`udev_available()` en systemd 262 comprueba
`path_is_read_only_fs("/sys/") <= 0`. El kernel ya monta sysfs respetando los
flags del llamante (sin forzar `RDONLY`), de modo que `fstatfs("/sys")` no
publica `ST_RDONLY`, `.device` deja de ser `unsupported` y
`ConditionPathIsReadWrite=/sys` de `systemd-udevd-kernel.socket` se cumple.
`path_is_mount_point("/sys")` no depende de ningún nodo extra de sysfs: usa
`statx(..., STATX_ATTR_MOUNT_ROOT)` y el kernel ya anuncia y marca
`STATX_ATTR_MOUNT_ROOT` para el objetivo de cada montaje
(`apply_statx_mount` en `kernel/src/syscall/fs/mod.rs`). Esa parte está fuera de
`kernel-fs`; los tests host de sysfs verifican el árbol, la resolución de
symlinks y la escritura de `uevent` a través de un montaje VFS RW.

### Integración en kernel (fuera de kernel-fs)

Con `/sys` en read-write, los symlinks de clase y `uevent` escribible, la
integración con systemd/udev ya está en `kernel` y `kernel-net`:

- **Grupo netlink 2 y unicast:** `kernel-net` acepta grupos 1/2/3, envíos
  usuario-usuario unicast/multicast y membresía `SOL_NETLINK`; udevd/manager y
  workers intercambian eventos por unicast y grupo 2.
- **Credenciales SCM:** `recvmsg` de netlink entrega `SCM_CREDENTIALS` con
  `SO_PASSCRED` y el kernel envía `0/0/0` para sus uevent.
- **Hook de re-emisión:** `kernel/src/net/uevent.rs` registra
  `on_sysfs_uevent` y difunde las escrituras sintéticas de `/sys/.../uevent` al
  grupo kernel 1; el replay al enlazar el socket cubre el coldplug.
- **Login y servicios:** la API nueva de montaje, `prctl(PR_CAP_AMBIENT, ...)`,
  `clone3` y el acceso a `/dev/ttyS0` están implementados; F6 alcanza
  `Multi-User System` y el login serie es verde en release KVM.

El antiguo desajuste del monitor de udev ya está resuelto en el kernel:
`format_mountinfo` (`kernel/src/proc_backend.rs`) publica como primer campo
`MountPoint::id()`, el mismo valor que `statx(STATX_MNT_ID)`/`statx(
STATX_MNT_ID_UNIQUE)` y `fdinfo`; los padres apuntan al montaje visible que
cubre cada entrada y los montajes ocultos por el `chroot` o por
`mount_table`/`mount_table_try` no aparecen. `dev_is_devtmpfs()` compara el ID
de `statx("/dev")` con el primer campo de `/proc/self/mountinfo` y ahora
coincide también después de remontar `/mnt`. Los tests host de
`proc_backend/tests.rs` comparan el primer campo de `mountinfo` con el lookup
de montaje que usa `statx` (`covering_mount`/`mount_id_for_path`) para el mismo
path en `/`, `/dev`, `/sys` y `/sys/fs/cgroup`, incluido el caso de `chroot`.

`kernel-tests/docs/matriz-y-variables.md` §Variables de los smokes mantiene la
lista de verificación en QEMU; la ejecución y sus resultados se documentan en
`kernel-tests`.

### Verificación

Host:

```bash
cargo test -p kernel-fs --offline
cargo clippy -p kernel-fs --all-targets --offline -- -D warnings
cargo fmt --check
```

Los tests de `sysfs` (22 en `tests.rs`, 4 en `uevent.rs`, 2 en
`replay_tests.rs`, 2 en `tpm_tests.rs`, 4 en `input_tests.rs`, 3 en
`net_tests.rs` + 2 unitarios de los modelos, 39 en total) cubren el árbol, los
atributos, los symlinks de clase y `/sys/dev/{char,block}`, el catálogo
dinámico de input (`event0..event2`, capacidades reales, `id/*`, uevent por
dispositivo, tope de ocho nodos, hook vacío que retira nodos/enlaces y
restauración del fallback), el catálogo dinámico de net (atributos estándar,
`speed` opcional, hook vacío y fallback), los cinco tty del replay, `tpm0`,
`card0`/`renderD128` con el padre virtio `device/`, la escritura de `uevent` con
acciones/UUID/argumentos válidos e inválidos, el hook y su ausencia, el evento
canónico al escribir por `/sys/class/tty/ttyS0/uevent`, `truncate`, `EROFS` en
nodos que no deben escribirse, la unicidad de inodos y la escritura VFS en
montaje RW.

QEMU, en orden (sólo el operador del smoke):

1. Comprobar que arrancan `systemd-udevd-kernel.socket` y
   `systemd-udevd.service` y que `systemctl status dev-ttyS0.device` no dice
   `unsupported`.
2. `udevadm info -a /sys/class/tty/ttyS0` y `udevadm info /dev/ttyS0`: el
   segundo ejercita `/sys/dev/char/4:64`, el symlink de clase y
   `SYSFS_MAGIC`; `udevadm trigger --type=all --action=add` no debe devolver
   `EROFS`.
3. Tras el soporte de grupo 2, `SCM_CREDENTIALS` y los envíos unicast,
   `udevadm monitor` debe mostrar el `add` de `ttyS0`;
   `systemctl show -p ActiveState dev-ttyS0.device` debe pasar a `active` y el
   job de `serial-getty@ttyS0.service` debe usar los bloqueos de login descritos
   arriba.
4. Buscar en el log `[UNSUPP]`/`Starting of /dev/ttyS0 unsupported` y
   `ConditionPathIsReadWrite=/sys failed`; no deben aparecer.

## 10. Extensiones de escritorio en procfs/sysfs (2026-12-19)

- **procfs:** `ProcBackend` añade con valores por defecto `check_process_access`,
  `proc_stat`, `cpuinfo`, `proc_net(name)`, `environ`, `auxv`, `smaps`, `io`,
  `sched`, `thread_ids`, `comm`/`set_comm`, `thread_count` y `read_memory`.
  El árbol suma `/proc/net`, `/proc/<pid>/{comm,statm,environ,auxv,smaps,io,
  sched,mem,task}`, `/proc/<pid>/task/<tid>/*` (tabla `COMM_NAMES` global para
  `comm` cuando el backend no la aporta) y `/proc/sys` pasa a tablas
  (`DIRS`/`FILES`) con knobs numéricos y `core_pattern`.
- **sysfs:** hooks nuevos `set_drm_connectors_hook`/`set_vt_active_hook` con
  tipos `DrmConnectorInfo` y `VtActiveHook` (thread-local en tests de
  `kernel-fs`). `Class` crece con siete clases sin `dev` (sound, backlight,
  power_supply, thermal, hwmon, leds, rfkill), `Class::Input` admite 32
  nodos y `Class::Drm` añade conectores dinámicos con `status/modes/edid/
  enabled/dpms/uevent`. El árbol incorpora `firmware/efi`, `module`,
  `bus/pci/*`, `bus/usb/*` y `devices/system/cpu/*`; los rangos de inodos
  anidados se reubicaron (subárboles input en 16384, padres DRM en 24576)
  para dejar espacio a 32 entradas y conectores.
