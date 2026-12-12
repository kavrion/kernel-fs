# Propósito y capa

Detalle canónico: [`tecnica/01-arquitectura-y-vfs.md`](tecnica/01-arquitectura-y-vfs.md) y
[`estructura.md`](estructura.md).

`kernel-fs` implementa la capa de ficheros del kernel: objetos del VFS,
resolución de paths, tabla de montajes y drivers de filesystem. Es la base real
y testeable sobre la que `kernel` monta `/`, `/dev`, `/proc`, `/mnt` y
`/overlay`, y la que integra ext4 RO/RW de `libs/ext4-ro`.

## Capa

Segunda capa de servicios. Depende de `kernel-abi` (tipos y errno),
`kernel-core` (`KernelError`/`KernelResult`, `SpinLock`) y de la librería local
`libs/ext4-ro` por path. No contiene `unsafe`.

## Dependencias

```text
kernel-fs -> kernel-abi, kernel-core, ext4-ro (path ../../libs/ext4-ro)
```

Sin crates externos. `no_std` + `alloc` cuando no se compila en tests.
