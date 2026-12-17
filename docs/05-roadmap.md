# Próximos pasos

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §límites.

1. Permisos POSIX y `mknod` de char/block/socket; la resolución de symlinks en
   el path walk (límite `MAX_SYMLINKS`), los FIFOs, `dirfd`, xattrs, `flock`,
   `readlink` y la creación de enlaces ya están cubiertos entre este crate y
   `kernel`, incluidos los symlinks dinámicos de devtmpfs.
2. Permisos POSIX reales (`umask`, comprobación de uid/gid) y `setattr`
   completo; los campos ya se guardan y reportan en tmpfs.
3. Dentry cache para ext4; la caché de bloques de 4 KiB con read-ahead y la
   caché de inodos por handles vivos ya están implementadas y las lecturas
   normales por descriptor usan el page cache read-through de `kernel`.
4. Compartición de páginas en tmpfs: los mapeos `MAP_SHARED` (RO y RW) ya
   comparten páginas pinneadas y hacen writeback al desmapear/`msync` mediante
   `shared_writable = true`; faltan seguimiento de páginas sucias y coherencia
   con `write(2)` concurrente, y `cache_sharable` sigue solo para inmutables.
5. btrfs RO: chunk tree, root tree y resolución de subvolúmenes `@`/`@home`.
6. overlay: workdir transaccional, ACLs, opaque dirs, redirect_dir y rename de
   directorios; la unificación de alias lower no copiados también queda
   pendiente. Hoy cubre whiteouts, copy-up de datos/metadatos/xattrs, symlinks,
   hard links y rename de ficheros.
7. procfs: ya cubre `uptime`, `meminfo`, `mounts`, `/proc/<pid>` reales,
   `fd`, `fdinfo`, `ns/{mnt,uts}` (enlaces mágicos resueltos por `kernel` en la
   resolución de paths y `access`), `self`, `loginuid`, `uid_map` y `limits` de
   login; faltan `/proc/<pid>/fd/N` con ruta real (hoy `file:[N]`),
   `/proc/sys/kernel/random/boot_id`, `sysconf`/`sysinfo` e `inotify` nativos.
   El kernel ya alinea el primer campo de `/proc/self/mountinfo` con
   `statx(STX_MNT_ID)`. En sysfs el hook `set_uevent_hook` ya se registra en
   `kernel/src/net/uevent.rs` y están `/sys/dev`, los symlinks de clase, los
   cinco tty del replay, `lo`/`eth0` en `net` (`ifindex`/`type`/`address` y
   `uevent` con `INTERFACE`/`IFINDEX`, incluido el snapshot
   `NETLINK_KOBJECT_UEVENT`), `tpm0` y la escritura de `uevent`; faltan el
   inventario dinámico/hotplug y el modelo real de dispositivos. `/proc/sys/
   kernel/random/boot_id`, `sysconf`/`sysinfo` e inotify nativo ya están en
   `kernel`.
8. devtmpfs con hotplug real: eventos, registro de drivers y
   creación/eliminación de nodos en caliente; los nodos de bloque ya existen y
   son de solo lectura. La metadata mutable (`set_mode`/`set_owner` con
   `DeviceMeta` atómico en nodos fijos, dinámicos, de bloque, symlinks y
   directorios), los symlinks dinámicos (`/dev/log`) y el alias `tty0` de
   consola (`4:0`) ya están cubiertos para `agetty`/`login` y systemd.
9. ext4 RW sin journal ya existe (ADR-0019) y sus metadatos mutables se
   guardan en memoria por montaje (`set_mode`/`set_owner`/`set_times`); faltan
   persistir esos cambios en disco con coherencia con `ext4-ro`, journal/replay,
   consistencia ante power-cut y htree. 9p ya es read-write (F3.3-c), pero
   siguen faltando sus xattrs y `mknod` de char/block/socket.
10. Integración `xpm`/`xpm-aur` sobre la escritura real y, más adelante,
    virtio-fs como alternativa a 9p; la deuda de servidor TCP y red externa
    queda en `kernel-tests`.

## Pendientes del workspace

Además de la deuda anterior, el workspace mantiene tres pendientes
obligatorios que condicionan el cierre:

1. Identidad Kavrion sin romper la ABI Linux: la identidad propia sigue
   pendiente aunque el contrato ABI de `kernel-abi` se mantiene.
2. Reducir el tiempo de arranque.
3. Garantizar la instalación completa de `xinstall`.

Límites de alcance del MVP: ping/ICMP sigue pendiente en red; LUKS y el btrfs
real (solo sonda de superbloque aquí) quedan fuera del MVP.
