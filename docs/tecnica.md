# kernel-fs — documentación técnica

**Versión:** 0.5 · **Fecha:** 2026-12-08 · **Estado:** VFS, paths, montajes,
tmpfs, CpioFs, procfs, devtmpfs, ext4 read-only y overlay read/write
implementados; btrfs en sonda; identidad de caché y hook de invalidación;
97 tests de host

---

## 1. Arquitectura

```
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
   ├── ProcFs (árbol estático sobre Tmpfs)
   ├── DevFs (devtmpfs estático con nodos char)
   ├── Ext4Fs (ext4 read-only sobre BlockDevice)
   ├── OverlayFs (lower RO + upper RW con whiteouts y copy-up)
   ├── Ext4 (probe)
   ├── Btrfs (probe)
   └── Sys (stub)
```

`Vfs` no conoce drivers concretos: solo recibe `MountPoint` con un
`Arc<dyn Inode>` raíz. `MountPoint` se construye a partir de un
`dyn FileSystem` mediante `Vfs::mount_fs`.

## 2. Módulos

| Módulo | Contenido |
|---|---|
| `vfs` | Traits, `InodeFile`, `Vfs`, `DirEntry`, `StatFs`, bits `S_IF*` |
| `path` | Normalización léxica, join contra `cwd`, split y validación |
| `mount` | Flags y punto de montaje |
| `block` | Trait `BlockDevice`, `BLOCK_SIZE` y `PartitionDevice` |
| `partition` | Parser MBR/GPT, CRC32, protective MBR y `Partition` |
| `tmpfs` | Driver en RAM completo para el subconjunto actual |
| `cpio_fs` | Initramfs read-only indexado por prefijo (`CpioFs`, `CpioEntrySpec`) |
| `ext4` | Estructuras on-disk y `probe`/`mount_ro` |
| `ext4_fs` | Adaptador VFS de `ext4-ro`: `Ext4Fs`, `Ext4Device`, inodos |
| `btrfs` | Superbloque, `probe`/`mount_ro` |
| `overlay` | Overlay read/write: merge, whiteouts, copy-up y `OverlayConfig` |
| `procfs` | procfs read-only con backend dinámico (`ProcBackend`) y fallback estático |
| `sysfs` | Esqueleto del FS de dispositivos |
| `devfs` | devtmpfs estático con nodos de carácter y callbacks de consola |

## 2.1 Identidad de caché e invalidación

`Inode::cache_id()` devuelve `Option<(fs_id, ino)>`. Cada instancia de
`Tmpfs`, `Ext4Fs` y `CpioFs` recibe un `fs_id` único de `next_fs_id()`, de modo
que el page cache del kernel indexa por `(fs_id, ino, página)` sin colisiones
entre montajes. `devfs`, `procfs`, `sysfs` y overlay devuelven `None`.

`set_modify_hook(hook)` instala un callback global que se invoca tras
`write`/`truncate` de tmpfs y antes de eliminar un hijo con `unlink`/`rmdir`.
El kernel lo usa para invalidar las páginas cacheadas; el hook se copia fuera
del lock y se llama sin mantenerlo.

## 2.2 CpioFs

`CpioFs::new(prefix, entries)` recibe `CpioEntrySpec { name, mode, data }` ya
parseadas (el parser newc vive en `kernel-libs` y lo usa `kernel`). Indexa solo
el subárbol bajo `prefix`, sintetiza directorios padre, asigna inos
deterministas sobre rutas ordenadas (root 1), conserva los datos como slices
`&'static [u8]`, incluye `.`/`..` en `readdir` y expone `cache_id`. Las
mutaciones quedan como `NotSupported`/`EROFS`.

## 3. Resolución de paths

`path::normalize` es léxica y no sigue symlinks:

- colapsa `//`, `.` y `..`;
- en paths absolutos `..` nunca sube de `/`;
- en relativos conserva `..` iniciales;
- rechaza NUL, componentes de más de 255 bytes, paths de más de 4096 bytes y
  profundidad mayor que `MAX_DEPTH` (`ELOOP`).

`path::resolve_at(cwd, path)` normaliza `cwd`, concatena el path relativo y
normaliza otra vez, de modo que `../../..` se recorta en `/`.

`Vfs::resolve` exige path absoluto. `Vfs::resolve_relative` aplica
`resolve_at`. El montaje ganador es el de prefijo más largo; el path restante
se recorre componente a componente con `Inode::lookup`.

Para no mantener el lock global durante I/O lento, `Vfs::mount_snapshot(path)`
clona el `MountPoint` ganador y devuelve el path normalizado; el llamador
suelta el lock y recorre con `vfs::walk_mount(&mount, path)`. El kernel usa
este camino en `stat_path`/`open_file`, de modo que los `lookup` de ext4 leen
el bloque sin el lock del registro de montajes. `create` y `mkdir` siguen
resolviendo bajo lock porque solo se usan con tmpfs.

## 4. Montajes

- `MountPoint::new` normaliza el target y exige que sea absoluto.
- `Vfs::mount` rechaza targets duplicados con `AlreadyExists`.
- `Vfs::umount` rechaza `/` con `Busy` y exige coincidencia exacta.
- `MountFlags` es interno del kernel, no el ABI `MS_*` de `mount(2)`.
- `MountFlags::RDONLY` se aplica en `Vfs::open`: abrir para escritura devuelve
  `EROFS`.
- No hay namespaces de montaje ni propagación todavía.

## 5. tmpfs

Cada nodo `TmpInode` guarda:

- `ino`, `parent`, `mode` (tipo + permisos);
- `Arc<AtomicU64>` para asignar inodos hijos;
- `SpinLock<NodeData>` con `File(Vec<u8>)` o `Dir(BTreeMap<String, ...>)`.

Los locks son por nodo, no globales. `readdir` devuelve `.` y `..` seguidos de
los hijos en orden determinista. Las escrituras dispersas rellenan con ceros y
el tamaño máximo por fichero es 64 MiB (`EFBIG`). `write`/`truncate` usan
`try_reserve` y devuelven `NoMemory` si falla la reserva; no hay `unwrap` en
código de kernel.

Errores principales: `ENOTDIR`, `EISDIR`, `ENOTEMPTY`, `EEXIST`, `ENOENT`,
`EFBIG`, `ENOMEM`.

## 5.1 procfs

`ProcFs` expone un árbol read-only con contenido resuelto bajo demanda. El
crate `kernel` registra un `ProcBackend` object-safe (`set_backend`) que
suministra uptime, meminfo, mounts, ids de proceso, `ProcProcess` (estado,
cmdline, maps, exe, fds), `self_pid` y `readlink`. Los inodos dinámicos
consultan el backend en `read`/`readdir`/`lookup`, mientras que
`/proc/self` es un directorio alias resuelto al pid actual.

Archivos soportados: `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`,
`mounts`, `/proc/<pid>/{stat,status,cmdline,maps,exe,fd,fd/N}` y
`/proc/self/...`. Si no hay backend, se mantiene un árbol estático de fallback
con el contenido anterior para no romper el boot ni los tests.

Limitaciones: `MemTotal` es una cota inferior del allocator, `PageTables` y
`Buffers` quedan a 0, `starttime` es 0, un hijo sin `execve` muestra cmdline
vacía, `fd/N` de fichero usa `file:[N]` y `mounts` usa el nombre del driver como
source.

## 5.2 devtmpfs

`DevFs::mount` reconstruye en cada llamada un árbol fijo de siete nodos de
carácter bajo un `DevDirectory` raíz (`S_IFDIR | 0o755`, inodo 1):

| Nodo | Modo | `read` | `write` |
|---|---|---|---|
| `null` | `S_IFCHR \| 0o666` | 0 (`EOF`) | descarta, devuelve `len` |
| `zero` | `S_IFCHR \| 0o666` | rellena con ceros | descarta, devuelve `len` |
| `full` | `S_IFCHR \| 0o666` | rellena con ceros | `ENOSPC` |
| `random` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `urandom` | `S_IFCHR \| 0o666` | xorshift64* | descarta, devuelve `len` |
| `console` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |
| `tty` | `S_IFCHR \| 0o600` | callback de consola | callback de consola |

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
`NotSupported`. No hay hotplug ni modelo de dispositivos.

## 5.3 overlay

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
upper. Los directorios se reportan siempre como `S_IFDIR | 0755`; el resto de
modos y tamaños salen de upper si existe y, si no, de lower. La implementación
no usa `unsafe`.

### Operaciones

| Operación | Semántica |
|---|---|
| `lookup` | Comprueba primero el whiteout `.wh.<name>` en upper; si existe, `ENOENT` aunque hubiera entrada upper. Después busca en upper y cae a lower. Las entradas upper `.wh.*` nunca son visibles. |
| `readdir` | Fusiona upper (sin `.wh.*`) y lower (sin las entradas ocultas por whiteout o por una entrada upper), añade `.`/`..` y ordena por nombre con `BTreeMap`. |
| `read` | Upper si existe; si no, lower. Directorio devuelve `EISDIR`. |
| `write`/`truncate` | Solo ficheros regulares. Si el fichero solo está en lower, crea la entrada en upper, copia los datos por bloques de 512 bytes y aplica la escritura/truncado. |
| `create`/`mkdir` | Escriben en upper; si existe una entrada lower visible devuelven `EEXIST`; si había un whiteout lo retiran antes de crear. Crear dentro de un directorio solo-lower copia primero el directorio (y sus padres) a upper con modo 0755. |
| `unlink` | Si hay entrada upper, la borra; si además existe en lower, crea `.wh.<name>`. Si solo existe en lower, crea el whiteout. Directorios devuelven `EISDIR`. |
| `rmdir` | Exige un directorio vacío en la vista fusionada; elimina la entrada upper (incluidos sus whiteouts internos) y crea `.wh.<name>` si queda una copia lower. |

Errores principales: `EROFS` sin upper escribible, `ENOTDIR`, `EISDIR`,
`ENOTEMPTY`, `EEXIST`, `ENOENT` y `ENAMETOOLONG` (nombres que no caben en un
whiteout).

### Límites

- Sin xattrs, ACLs, `security.capability` ni copy-up de metadata de ficheros o
  directorios; solo se copian datos y el modo básico del fichero.
- Sin opaque directories, `redirect_dir`, `index`, `metacopy` ni workdir real.
- El copy-up de directorios crea la cadena de padres en upper, pero no copia su
  contenido ni sus atributos; el contenido sigue leyéndose de lower.
- El prefijo `.wh.` está reservado en upper: `create`/`mkdir`/`unlink`/`rmdir`
  lo rechazan con `EINVAL`. Una entrada lower llamada `.wh.*` queda oculta si
  upper tiene el whiteout correspondiente.
- Sin semántica completa de ficheros abiertos y desenlazados ni rename/link.
- Sin page cache: cada lectura de lower va al inodo subyacente.

## 6. ext4

### 6.1 Sonda on-disk (`ext4.rs`)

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

### 6.2 Montaje read-only (`ext4_fs.rs`)

`kernel-fs` depende de `libs/ext4-ro` por path. El adaptador tiene dos piezas:

- `block::BlockDevice`: `block_size() -> u32` y
  `read_blocks(first, buf) -> KernelResult<()>`; lecturas síncronas, buffer no
  vacío y múltiplo del tamaño de bloque.
- `Ext4Device`: envuelve `Arc<dyn BlockDevice>` e implementa el trait
  homónimo de `ext4-ro`; traduce cualquier error del dispositivo a
  `ext4_ro::Error::Io`.
- `Ext4Fs::new(device)`: llama `ext4_ro::Ext4::mount`, valida el inodo raíz
  (`ino` 2) y guarda el parser y el dispositivo dentro de
  `Arc<SpinLock<Ext4<Ext4Device>>>`. Copia `block_size`, número de bloques,
  inodos y libres para `statfs`.

`Ext4Inode` guarda el `Arc` del estado, la ruta absoluta, `ino`, `mode`
(incluye bits de tipo), `size` y `FileType`. Las operaciones son:

| Operación | Implementación |
|---|---|
| `ino`/`mode`/`size`/`file_type` | Metadatos capturados al crear el inodo. |
| `lookup(name)` | `ext4.lookup(ino, name)` y ruta hija `parent/name`; no hay symlink resolution en el VFS. |
| `readdir()` | `ext4.readdir(path)` y mapeo de `DirEntry`/`FileType`. |
| `read(offset, buf)` | `ext4.inode(ino)` y `ext4.read_at(inode, offset, buf)` bajo el lock del parser. |
| `write`/`create`/`mkdir`/`unlink`/`rmdir`/`truncate` | `KernelError::Abi(Errno::EROFS)`. |

El lock del ext4 cubre dispositivo y parser y se toma durante el I/O; el VFS
no se toca desde los inodos. `Ext4Fs` implementa `FileSystem` con nombre
`ext4`, `mount` que exige `MountFlags::RDONLY` (si no, `EROFS`) y devuelve la
raíz ya montada, y `statfs` con `blocks_free = blocks_available = 0`
(montaje read-only).

Los errores de `ext4-ro` se traducen a `KernelError`: `NotFound`,
`ENOTDIR`, `EISDIR`, `ENAMETOOLONG`, `ELOOP`, `NoMemory`, `NotSupported` para
features no soportadas y `Corrupted`/`Io` para el resto.

Limitaciones: sin escritura, journal replay, page cache, xattrs ni ACLs; un
solo dispositivo por montaje; cada lectura vuelve al disco (sin caché de
inodos/extents). El overlay es un driver independiente y no envuelve a ext4.

## 7. btrfs

Superbloque de 200 bytes (prefijo de los 4096 on-disk), magic `_BHRfS_M` en el
offset 64. `probe(image)` lo lee en el offset `0x10000`. `validate` exige
magic válido, `total_bytes > 0`, `num_devices > 0`, `sectorsize` potencia de
dos y al menos 4096, y `nodesize` potencia de dos, `>= sectorsize` y
`<= 65536`. Un superbloque válido termina en `NotSupported`; nunca se escribe.

## 8. Errores

Se usa `kernel_core::KernelError`; cuando hace falta un errno concreto se envuelve
con `KernelError::Abi(Errno::E*)`. Todas las APIs públicas devuelven
`KernelResult`, sin pánicos por entradas malformadas.

## 9. Tests

| Test | Tests | Cubre |
|---|---:|---|
| `path::tests::*` | 5 | normalización, join, límites, split |
| `tmpfs::tests::*` | 7 | crear/leer/escribir, sparse, truncate, readdir, errores |
| `procfs::tests::*` | 9 | backend dinámico, `self`, readlink, fallback, `EROFS`, VFS `ro` |
| `devfs::tests::*` | 6 | árbol y modos de nodos, null/zero/full, random, callbacks de consola, `ENXIO`, mutaciones |
| `vfs::tests::*` | 5 | resolución, montaje anidado, `ro`, umount |
| `mount::tests::*` | 3 | flags y cobertura de prefijos |
| `ext4::tests::*` | 7 | magic, geometría, offsets, extents, `mount_ro` |
| `ext4_fs::tests::*` | 3 | adaptador de dispositivo, error de montaje, mapeo de errores |
| `btrfs::tests::*` | 7 | magic, geometría, offsets, `mount_ro` |
| `overlay::tests::*` | 12 | lower RO, upper RW, whiteouts, copy-up, merge, directorios, errores y `RDONLY` |
| `sysfs` | 1 | nombre y `NotSupported` |
| `block::tests::*` | 6 | CRC32, lectura de sectores, PartitionDevice y límites |
| `partition::tests::*` | 13 | MBR/GPT válidos, protective MBR, CRC, capacidad y errores |
| **Total** | **97** | |

## 10. Limitaciones y próximos pasos

- Sin symlink resolution ni `openat2`; `MAX_SYMLINKS` queda reservado para
  cuando exista esa resolución.
- Sin `rename`, `link` ni `readlink`.
- Sin dentry/page cache, writeback ni `mmap`.
- tmpfs sin cuotas globales ni swap.
- btrfs solo sonda; falta el recorrido real.
- ext4 es read-only y sin caché; no hay escritura, journal, xattrs ni ACLs.
- overlay funciona sobre dos `InodeRef`, pero sin workdir transaccional,
  xattrs/ACL, opaque dirs, redirect_dir ni copy-up recursivo de metadata.
- Sin hook de `poll` en el VFS: la readiness de ficheros y pipes la calcula
  `kernel` sobre los objetos de fd. Sin locks POSIX ni ioctl.
- procfs depende del backend del kernel para los datos vivos; sin él cae al
  árbol estático. No hay `siginfo`, RSS exacto ni contadores completos.
- devtmpfs es estático: sin hotplug, sin modelo de dispositivos, sin nodos de
  bloque y sin permisos reales; `random`/`urandom` no son criptográficos. Los
  PTY reales viven en `kernel` (`pty`), no en este driver.
- `sysfs` devuelve `NotSupported` por diseño.
