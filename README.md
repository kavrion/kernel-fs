# kernel-fs — VFS y filesystems de kernel

## Propósito

`kernel-fs` implementa la capa de ficheros del kernel: objetos del VFS,
resolución de paths, tabla de montajes y drivers de filesystem. El objetivo de
la fase actual es tener una base real y testeable sobre la que `kernel`
pueda montar `/`, `/tmp` y `/run`, y preparar la lectura de rootfs Arch.

## Capa

Segunda capa de servicios. Depende solo de `kernel-abi` (tipos y errno) y
`kernel-core` (`KernelError`/`KernelResult`, `SpinLock`). No contiene `unsafe`.

## Interfaz pública

- `vfs`: traits `Inode`, `File`, `FileSystem` y `Mount`; `InodeFile`; `Vfs`
  (registro de montajes, `resolve`, `open`, `create`, `mkdir`, `unlink`,
  `rmdir`); `DirEntry`, `FileType`, `StatFs` y constantes `S_IF*`.
- `path`: `normalize`, `resolve_at`, `split_parent`, `validate_name` y límites
  (`MAX_PATH_LEN`, `MAX_NAME_LEN`, `MAX_SYMLINKS`, `MAX_DEPTH`).
- `mount`: `MountFlags` (`RDONLY`, `NOEXEC`, `NOSUID`, ...) y `MountPoint`.
- `tmpfs`: `Tmpfs` funcional en RAM con directorios, ficheros, lectura,
  escritura, truncado, `lookup`, `readdir`, `unlink` y `rmdir`.
- `ext4`: `Ext4Superblock`, `Ext4Inode`, `Ext4ExtentHeader`, `Ext4Extent`,
  `Ext4ExtentIndex`, `probe` y `mount_ro` (valida magic y devuelve
  `NotSupported`).
- `btrfs`: `BtrfsSuperblock`, `probe` y `mount_ro` (magic `_BHRfS_M` y
  `NotSupported`).
- `overlay`, `procfs`, `sysfs`, `devfs`: tipos de driver que aceptan la
  configuración y devuelven `NotSupported`.

## Dependencias

```
kernel-fs -> kernel-abi, kernel-core
```

Sin crates externos. `no_std` + `alloc` cuando no se compila en tests.

## Estado

- VFS, normalización de paths, montajes y tmpfs: implementados y con tests de
  host.
- ext4: estructuras de superbloque/inodo/extent y sonda de montaje; recorrido
  de inodos, extents y directorios pendiente.
- btrfs: superbloque y sonda; árboles chunk/root/extent pendientes.
- overlay/proc/sys/dev: esqueletos que devuelven `NotSupported`.
- Sin page cache, dentry cache, symlinks, xattrs, locks ni permisos por
  proceso todavía.

## Cómo probar

```bash
cargo test -p kernel-fs
cargo check -p kernel-fs
```

## Próximos pasos

1. Añadir symlinks y límite de 40 enlaces en la resolución.
2. Dentry cache y page cache por inodo.
3. Permisos POSIX (`uid`/`gid`/`umask`) y `setattr`.
4. ext4 RO: group descriptors, inodos, extents y directorios htree.
5. btrfs RO: chunk tree, root tree y resolución de subvolúmenes `@`/`@home`.
6. overlay con whiteouts y copy-up.
7. procfs/sysfs/devtmpfs conectados al modelo de dispositivos.

## License

GPL-3.0-or-later. Copyright (C) 2026 xscriptor <x@xscriptor.com>. See `LICENSE`.

## Workspace

This repository is part of the Kavrion kernel workspace. Cross-repo crates use
sibling path dependencies (`../kernel-*`); check out the full workspace to build.
