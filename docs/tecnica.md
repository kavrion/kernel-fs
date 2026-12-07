# kernel-fs — documentación técnica

**Versión:** 0.1 · **Estado:** implementación parcial con tests de host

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
   ├── Ext4 (probe)
   ├── Btrfs (probe)
   └── Overlay/Proc/Sys/Dev (stubs)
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
| `tmpfs` | Driver en RAM completo para el subconjunto actual |
| `ext4` | Superbloque, inodo, extentos, `probe`/`mount_ro` |
| `btrfs` | Superbloque, `probe`/`mount_ro` |
| `overlay` | Configuración de capas; montaje no soportado |
| `procfs` | Esqueleto del FS sintético |
| `sysfs` | Esqueleto del FS de dispositivos |
| `devfs` | Esqueleto de devtmpfs |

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

## 4. Montajes

- `MountPoint::new` normaliza el target y exige que sea absoluto.
- `Vfs::mount` rechaza targets duplicados con `AlreadyExists`.
- `Vfs::umount` rechaza `/` con `Busy` y exige coincidencia exacta.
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

## 6. ext4

Estructuras `#[repr(C)]` que replican el prefijo on-disk:

- superbloque: 104 bytes, magic en el offset 56 (`0xEF53`);
- inodo: 160 bytes;
- extent header/extent/idx: 12 bytes, magic `0xF30A`.

`parse` solo valida tamaño y magic. `validate` comprueba contadores no nulos,
tamaño de bloque (`1024 << log_block_size`, log <= 6) y tamaño de inodo.
`mount_ro(source, superbloque)` parsea, valida y devuelve `NotSupported`.
`probe(image)` lee el superbloque en el offset 1024. El journal no se reproduce.

## 7. btrfs

Superbloque de 200 bytes (prefijo de los 4096 on-disk), magic `_BHRfS_M` en el
offset 64. `probe(image)` lo lee en el offset `0x10000`. `validate` exige
`sectorsize`/`nodesize` potencia de dos, `nodesize >= sectorsize` y
`total_bytes > 0`. Un superbloque válido termina en `NotSupported`; nunca se
escribe.

## 8. Errores

Se usa `kernel_core::KernelError`; cuando hace falta un errno concreto se envuelve
con `KernelError::Abi(Errno::E*)`. Todas las APIs públicas devuelven
`KernelResult`, sin pánicos por entradas malformadas.

## 9. Tests

| Test | Cubre |
|---|---|
| `path::tests::*` | normalización, join, límites, split |
| `tmpfs::tests::*` | crear/leer/escribir, sparse, truncate, readdir, errores |
| `vfs::tests::*` | resolución, montaje anidado, `ro`, umount |
| `mount::tests::*` | flags y cobertura de prefijos |
| `ext4::tests::*` | magic, geometría, offsets, extents, `mount_ro` |
| `btrfs::tests::*` | magic, geometría, offsets, `mount_ro` |
| stubs | nombre y `NotSupported` |

## 10. Limitaciones y próximos pasos

- Sin symlink resolution ni `openat2`.
- Sin dentry/page cache, writeback ni `mmap`.
- tmpfs sin cuotas globales ni swap.
- ext4/btrfs solo sonda; falta el recorrido real.
- Sin xattrs, ACLs, locks, `poll` ni ioctl.
- Los stubs devuelven `NotSupported` por diseño.
