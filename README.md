# kernel-fs — VFS y filesystems de kernel

Capa de ficheros del kernel: objetos del VFS, resolución de paths, tabla de
montajes y drivers de filesystem. Es la base sobre la que `kernel` monta `/`,
`/dev`, `/proc`, `/mnt` y `/overlay`, e integra ext4 RO/RW de `libs/ext4-ro`.

Estado: VFS, paths, montajes, tmpfs, `CpioFs`, ext4 RO/RW (metadatos, xattrs y
`mknod` persistentes vía `ext4-ro`), vfat FAT12/16/32 read-write con LFN
UTF-16LE, devpts sobre la capa PTY, 9P2000.L read-write, overlay read/write,
cgroup2 (`memory.*`/`pids.*`) y devtmpfs con symlinks dinámicos y alias `tty0`
de consola implementados; btrfs en sonda; `sysfs`
publica tty/block/net/input/tpm con symlinks de clase, `net` e `input` desde
registros vivos con hook (`lo`/`eth0` con `ifindex`/`iflink`/`flags`/`mtu`/
`address`/`operstate`/`carrier`/`speed` y `event0..eventN` con capacidades
`ev`/`key`/`rel`/`abs`/`msc`/`sw`/`led`/`snd`, `id/*` y `uevent`), los cinco
tty del replay, el mapa `/sys/dev` y `uevent` escribible con hook de
re-emisión; procfs expone `/proc/<pid>/ns/{mnt,uts}` y readlink de
`/proc/<pid>/exe` relativo al root lógico del proceso. `shared_writable` permite
mapeos `MAP_SHARED` escribibles en tmpfs con writeback al inodo. `readdir_cached`
comparte listados inmutables en ext4/tmpfs y `getdents` los empaqueta sin
reconstruirlos en cada llamada. Lectores ISO9660 (Rock Ridge/Joliet) y
SquashFS (gzip/LZ4) y dispositivos loop (`/dev/loop-control`, `LOOP_SET_FD`,
etc.) permiten al live montar su propio medio con el kernel Kavrion; ext4
soporta ACL POSIX en xattrs, escritura diferida con volcado al soltar el último
inodo y rutas rápidas de creación en directorios grandes. 401 tests de host.
La ISO live y el sistema instalado arrancan ambos con Kavrion.

| Página | Contenido |
|---|---|
| [docs/01-proposito.md](docs/01-proposito.md) | Propósito, capa y dependencias del crate. |
| [docs/02-interfaz-publica.md](docs/02-interfaz-publica.md) | API pública por módulo: VFS, paths, drivers, bloque y dispositivo. |
| [docs/03-estado.md](docs/03-estado.md) | Estado por bloques F3/F4 y límites conocidos. |
| [docs/04-build-y-testing.md](docs/04-build-y-testing.md) | Comandos de test y comprobación. |
| [docs/05-roadmap.md](docs/05-roadmap.md) | Próximos pasos de filesystems, VFS y devtmpfs. |
| [docs/06-licencia-y-referencias.md](docs/06-licencia-y-referencias.md) | Documentación relacionada, licencia y workspace. |
| [docs/README.md](docs/README.md) | Portal de documentación, mapa por tareas y estado. |

Licencia: doble GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Ver `LICENSE`, `LICENSE-GPL-3.0` y `COMMERCIAL.md`.

Workspace: parte del workspace del kernel Kavrion; los crates entre repos usan dependencias `path` hermanas (`../kernel-*`).
