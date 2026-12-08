# kernel-fs — documentación

Índice de la documentación de `kernel-fs`, la capa de ficheros del kernel:
VFS, resolución de paths, tabla de montajes y drivers de filesystem.

## Propósito

`kernel-fs` ofrece a `kernel` la base para montar `/`, `/tmp`, `/run`,
`/proc`, `/dev`, `/mnt` y `/overlay`: objetos del VFS, normalización y
resolución de paths, registro de montajes, tmpfs en RAM, procfs estático,
devtmpfs estático, un montaje ext4 read-only sobre `libs/ext4-ro` y un overlay
read/write sobre dos árboles resueltos. No contiene `unsafe` ni crates
externos; fuera de tests es `no_std` + `alloc`.

## Estado actual

- VFS, paths, montajes y tmpfs: implementados y cubiertos por tests de host.
- procfs: árbol estático read-only; no refleja estado real del kernel ni
  procesos.
- devtmpfs: árbol estático de siete nodos de carácter; sin hotplug, modelo de
  dispositivos ni block devices.
- ext4: montaje read-only real sobre un `BlockDevice` (`Ext4Fs`): superbloque,
  descriptores, inodos, extents, directorios, symlinks y lecturas; sin
  escritura, journal ni page cache. El kernel lo monta en `/mnt`.
- btrfs: superbloque, validación y `probe`; `mount_ro` termina en
  `NotSupported` porque falta el recorrido real.
- overlay: montaje read/write sobre lower RO + upper RW con whiteouts
  `.wh.<name>`, copy-up de datos, creación de directorios upper al modificar un
  subárbol lower y `readdir` fusionado; `OverlayFs::new` valida los tres
  directorios y `MountFlags::RDONLY` ignora upper. Sin xattrs/ACL, opaque dirs,
  redirect_dir, `rename`, workdir real ni copy-up de metadatos.
- sysfs: placeholder que devuelve `NotSupported`.
- 61 tests de host en los módulos de `src/`; los tests de imagen real de
  `ext4-ro` viven en `libs/ext4-ro/tests` y se ejecutan con el workspace.

## Por dónde empezar

1. `../README.md`: propósito, interfaz pública y comandos rápidos.
2. `tecnica.md`: diseño del VFS, montajes, tmpfs, overlay, procfs, devtmpfs y
   formato on-disk de ext4/btrfs.
3. `estructura.md`: árbol de `src/`, responsabilidad de cada archivo, dónde
   añadir código y límites del repo.

Si vas a **consumir** la API, empieza por `tecnica.md`. Si vas a **añadir** un
filesystem, un nodo especial o un test, empieza por `estructura.md`.

## Documentos

| Documento | Contenido |
|---|---|
| `../README.md` | Resumen del crate, interfaz pública y comandos de build/test. |
| `tecnica.md` | Arquitectura, resolución de paths, montajes, cada driver y errores. |
| `estructura.md` | Árbol de `src/`, mapa de módulos, tests y límites de dependencia. |

## Verificación

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```

Los tests son de host (`cfg(test)`); los e2e de arranque y VFS viven en
`kernel-tests`, no en este repo.
