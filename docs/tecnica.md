# kernel-fs — documentación técnica

**Versión:** 0.15 · **Fecha:** 2026-12-15 · **Estado:** VFS, paths, montajes,
tmpfs con metadatos/enlaces locales (symlink, hard links, rename, chmod/chown/
utimensat), xattrs `user.*` y `mknod` de ficheros/FIFOs, CpioFs, procfs,
devtmpfs con registro global de bloques, caracteres dinámicos y symlinks
dinámicos (incluido `/dev/log`), ext4 read-only/read-write, 9P2000.L read-write,
overlay read/write con symlinks, hard links, rename de ficheros y copy-up de
datos/metadatos/xattrs implementados (F3.1-a/F3.1-b/F3.1-c, F3.3-a/F3.3-b/
F3.3-c); btrfs en sonda; ext4 implementa datos y namespace RW sobre bloques
escribibles y metadata mutable en memoria por montaje (`set_mode`/`set_owner`/
`set_times`, sin persistencia en disco);
identidad de caché, hook de invalidación, política `cache_sharable` y `shared_writable` para mapeos compartidos escribibles; cgroup2
con atributos core, `memory.*` y `pids.*` en memoria; la tabla de montajes
soporta sobremontaje, bind (`MS_BIND`/`MS_REC`), `MS_REMOUNT`, `MS_MOVE` y
`MNT_DETACH` sin namespaces por proceso; caché de bloques de 4 KiB e inodos por montaje en ext4; 287 tests de host.

El detalle está dividido por dominio. Este archivo solo indexa; no repite
contratos ni tablas de operaciones.

## Documentos

| Archivo | Contenido | Cuándo usarlo |
|---|---|---|
| [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) | Arquitectura, mapa de módulos, contrato de `Inode` (metadatos/enlaces/xattrs/`mknod`), identidad de caché e invalidación, CpioFs, resolución de paths y montajes. | Para consumir el VFS, añadir un filesystem o depurar un path o un montaje. |
| [`tecnica/02-filesystems.md`](tecnica/02-filesystems.md) | tmpfs (symlinks, hard links, FIFOs, metadatos, rename y xattrs), procfs, devtmpfs (nodos de carácter, registro de bloque y symlinks dinámicos), overlay (modelo, operaciones, xattrs y límites), ext4 RO/RW y metadata mutable en memoria, btrfs, 9P2000.L read-write, cgroup2 (`memory.*`/`pids.*` en memoria) y sysfs (árbol, symlinks de clase, `/sys/dev`, `uevent` escribible con hook y diagnóstico de `.device` en systemd). | Para entender o modificar el comportamiento de un driver concreto. |
| [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) | Contrato de errores, suite de host (287 tests) y limitaciones/próximos pasos. | Para validar un cambio, revisar deuda o planificar F3. |

## Regla de lectura

- `docs/README.md` es el portal: orienta, enlaza tareas y resume el estado.
- `tecnica.md` (este archivo) es el índice: elige el dominio y no duplica el
  diseño.
- `tecnica/NN-*.md` es el detalle: conserva contratos, tablas y límites.
- `estructura.md` describe el árbol de `src/`, la responsabilidad por archivo y
  dónde añadir código.

## Convenciones

- Documentación en español; identificadores y comentarios de código en inglés.
- Sin `unsafe` y sin crates externos; `std` solo en tests.
- Los errores concretos se envuelven con `KernelError::Abi(Errno::E*)`.
- Si cambia un contrato del VFS, actualiza el documento de dominio, los tests
  del módulo y `docs/README.md` en el mismo cambio.
