# kernel-fs — VFS y filesystems de kernel

## Propósito

`kernel-fs` implementa la capa de ficheros del kernel: objetos del VFS,
resolución de paths, tabla de montajes y drivers de filesystem. Es la base real
y testeable sobre la que `kernel` monta `/`, `/dev`, `/proc`, `/mnt` y
`/overlay`, y la que integra la lectura de ext4 read-only de `libs/ext4-ro`.

## Capa

Segunda capa de servicios. Depende de `kernel-abi` (tipos y errno),
`kernel-core` (`KernelError`/`KernelResult`, `SpinLock`) y de la librería local
`libs/ext4-ro` por path. No contiene `unsafe`.

## Interfaz pública

- `vfs`: traits `Inode`, `File`, `FileSystem` y `Mount`; `InodeFile`; `Vfs`
  (registro de montajes, `mount`, `mount_fs`, `umount`, `resolve`,
  `resolve_relative`, `mount_snapshot`, `open`, `create`, `mkdir`, `unlink`,
  `rmdir`), `walk_mount`; `DirEntry`, `FileType`, `StatFs` y constantes
  `S_IF*`.
- `path`: `normalize`, `resolve_at`, `split_parent`, `validate_name` y límites
  (`MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`).
- `mount`: `MountFlags` (`RDONLY`, `NOEXEC`, `NOSUID`, ...) y `MountPoint`.
- `tmpfs`: `Tmpfs` funcional en RAM con directorios, ficheros, lectura,
  escritura, truncado, `lookup`, `readdir`, `unlink` y `rmdir`.
- `cpio_fs`: `CpioFs` read-only sobre una lista de `CpioEntrySpec` ya parseadas
  del initramfs; indexa un prefijo (`usr`, `lib`, `lib64`) y expone inodos con
  `lookup`/`readdir`/`read` sin copiar los datos.
- Identidad de caché: `Inode::cache_id() -> Option<(u64, u64)>`, `next_fs_id`
  y `set_modify_hook`/`notify_modified` para invalidar el page cache de tmpfs.
- `block`: trait `BlockDevice` (`block_size`, `read_blocks`) para dispositivos
  de bloques síncronos y de solo lectura; `BLOCK_SIZE = 512` y
  `PartitionDevice` (vista read-only de una partición).
- `partition`: parser MBR/GPT (`read_partitions`, `read_partitions_with_capacity`),
  CRC32 IEEE, protective MBR y `Partition { index, start_lba, sectors, kind }`.
- `ext4`: estructuras on-disk (`Ext4Superblock`, `Ext4Inode`,
  `Ext4ExtentHeader`, `Ext4Extent`, `Ext4ExtentIndex`) y sonda `probe`/
  `mount_ro` (valida magic y devuelve `NotSupported`).
- `ext4_fs`: `Ext4Fs` (monta `ext4_ro::Ext4` sobre un `Arc<dyn BlockDevice>`)
  y `Ext4Device` (adaptador al trait de `ext4-ro`). Expone la raíz como
  `InodeRef`, `lookup`/`readdir`/`read` reales y mutaciones `EROFS`.
- `btrfs`: `BtrfsSuperblock`, `probe` y `mount_ro` (magic `_BHRfS_M` y
  `NotSupported`).
- `procfs`: `ProcFs` read-only con backend dinámico inyectable (`ProcBackend`):
  `uptime`, `meminfo`, `version`, `cmdline`, `filesystems`, `mounts`,
  `/proc/<pid>/{stat,status,cmdline,maps,exe,fd}`, alias `/proc/self`; mantiene
  un árbol estático de fallback si no hay backend.
- `devfs`: `DevFs`, devtmpfs estático con nodos de carácter reales
  (`null`, `zero`, `full`, `random`, `urandom`, `console`, `tty`, `ptmx`) y el
  directorio `pts/`; `set_console_io` conecta la consola y `FileSystem::mount`
  construye el árbol. La apertura real de `/dev/ptmx` y `/dev/pts/N` la
  intercepta `kernel` para crear pares PTY.
- `overlay`: `OverlayFs::new(lower, upper, work)` monta un overlay read/write
  sobre dos `InodeRef` de directorio; `lookup`/`read` leen upper y caen a lower,
  `create`/`mkdir`/`write`/`truncate` escriben en upper con copy-up, `unlink`/
  `rmdir` crean whiteouts `.wh.<name>`, y `readdir` fusiona ambas capas. El
  workdir se valida pero no se usa. `OverlayConfig` conserva el triple textual
  lower/upper/work para el futuro parser de datos de montaje.
- `sysfs`: placeholder que devuelve `NotSupported`.

## Dependencias

```
kernel-fs -> kernel-abi, kernel-core, ext4-ro (path ../../libs/ext4-ro)
```

Sin crates externos. `no_std` + `alloc` cuando no se compila en tests.

## Estado

- VFS, normalización de paths, montajes, tmpfs, `CpioFs` e identidad de caché:
  implementados; la suite de host suma 74 tests.
- procfs: árbol estático read-only con `mount` y `readdir` funcionales; no
  refleja estado real del kernel ni procesos, y `self/` y `1/` comparten el
  mismo contenido fijo.
- devtmpfs: árbol estático de siete nodos de carácter. No hay hotplug, modelo
  de dispositivos ni block devices: el árbol se reconstruye en cada `mount` y
  nunca cambia mientras está montado. `random`/`urandom` usan xorshift64*
  (no son CSPRNG); `console`/`tty` dependen de callbacks instalados por el
  kernel y devuelven `ENXIO` si faltan. `full` responde `ENOSPC` en escritura.
- ext4: recorrido read-only real mediante `libs/ext4-ro`; `Ext4Fs::new`
  valida superbloque/descriptores y expone raíz (`ino` 2), `lookup`,
  `readdir` y `read` sobre un `BlockDevice`. Montado por el kernel en `/mnt`
  (ver `kernel`), siempre `RDONLY`. Sin escritura, journal replay ni page
  cache; un solo dispositivo por montaje. El overlay es un driver aparte
  (`overlay.rs`) que compone dos árboles ya resueltos, no una capa de ext4.
- btrfs: superbloque y sonda; árboles chunk/root/extent pendientes.
- overlay: funcional read/write sobre dos `InodeRef` (lower RO + upper RW) con
  whiteouts `.wh.<name>` y copy-up de ficheros; crea los directorios upper que
  falten al modificar un subárbol lower. Sin xattrs/ACL, opaque dirs,
  redirect_dir, `rename`, workdir real ni copy-up recursivo de metadatos; el
  prefijo `.wh.` queda reservado en upper.
- sysfs: placeholder que devuelve `NotSupported`.
- Sin page cache, dentry cache, symlinks, xattrs, locks ni permisos por
  proceso todavía.

## Cómo probar

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```

## Próximos pasos

1. Añadir symlinks y límite de 40 enlaces en la resolución.
2. Dentry cache y page cache por inodo.
3. Permisos POSIX (`uid`/`gid`/`umask`) y `setattr`.
4. Page cache y caché de inodos/extents para ext4; hoy cada lectura relee
   metadatos y no hay cache.
5. btrfs RO: chunk tree, root tree y resolución de subvolúmenes `@`/`@home`.
6. overlay: workdir transaccional, copy-up de metadatos/xattrs, opaque dirs y
   redirect_dir; hoy el demo cubre whiteouts y copy-up de datos.
7. procfs dinámico (`uptime`, `meminfo`, `mounts`, `/proc/<pid>` reales) y
   sysfs conectado al modelo de dispositivos.
8. devtmpfs con hotplug real: registro de drivers, creación/eliminación de
   nodos en caliente y dispositivos de bloque.

## Documentación

- `docs/README.md`: índice, propósito, estado y por dónde empezar.
- `docs/tecnica.md`: diseño del VFS, montajes y cada filesystem.
- `docs/estructura.md`: árbol de `src/`, responsabilidades, tests y límites.

## License

GPL-3.0-or-later. Copyright (C) 2026 xscriptor <x@xscriptor.com>. See `LICENSE`.

## Workspace

Este repositorio forma parte del workspace del kernel Kavrion. Los crates entre
repos usan dependencias de path hermanas (`../kernel-*`); clona el workspace
completo para compilar.
