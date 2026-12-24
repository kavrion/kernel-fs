# Próximos pasos

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §límites.

1. Permisos POSIX, `mknod` de char/block/socket en tmpfs/ext4, la resolución de
   symlinks en el path walk (límite `MAX_SYMLINKS`), los FIFOs, `dirfd`, xattrs,
   `flock`, `readlink` y la creación de enlaces ya están cubiertos entre este
   crate y `kernel`, incluidos los symlinks dinámicos de devtmpfs.
2. Permisos POSIX reales (`umask`, comprobación de uid/gid) y `setattr`
   completo; los campos ya se guardan y reportan en tmpfs.
3. La caché de bloques de 4 KiB con read-ahead, la caché de inodos por handles
   vivos (`Weak<InodeSlot>`) y la caché de directorios por montaje de ext4
   (`ext4_fs/dir_cache.rs`, LRU acotada a 16384 entradas, invalidada en las
   mutaciones) ya están implementadas; las lecturas normales por descriptor
   usan el page cache read-through de `kernel`. El VFS sigue sin dentry cache
   global.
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
   creación/eliminación de nodos en caliente; los nodos de bloque ya existen
   (escribibles si el dispositivo lo permite). La metadata mutable (`set_mode`/`set_owner` con
   `DeviceMeta` atómico en nodos fijos, dinámicos, de bloque, symlinks y
   directorios), los symlinks dinámicos (`/dev/log`) y el alias `tty0` de
   consola (`4:0`) ya están cubiertos para `agetty`/`login` y systemd.
9. ext4 RW sin journal ya existe y persiste en disco metadatos, xattrs y
   `mknod` mediante `ext4-ro` (`set_inode_*`, `set_xattr`, `dev_t` en
   `i_block[0]`); los htree de profundidad 0 se convierten a lineales y los de
   mayor profundidad/`EA_INODE` se rechazan, sin dentry cache global y con un
   solo dispositivo por montaje. Faltan journal/replay, consistencia
   transaccional ante power-cut y htree de mayor profundidad. 9p ya es
   read-write (F3.3-c), pero siguen faltando sus xattrs y `mknod` de
   char/block/socket.
10. Integración `xpm`/`xpm-aur` sobre la escritura real y, más adelante,
    virtio-fs como alternativa a 9p; la deuda de servidor TCP y red externa
    queda en `kernel-tests`.

## Pendientes del workspace

Además de la deuda anterior, el estado de los pendientes obligatorios
(2026-12-17) es:

1. Identidad Kavrion sin romper la ABI Linux: cerrada con
   `kernel-abi/src/identity.rs` (`SYSNAME="Linux"`, `PRODUCT="Kavrion"`,
   release `0.1.0-kavrion`, `VERSION_LINE` de Kavrion); verificada en VM con
   `uname -a`, `hostnamectl` y `/proc/sys/kernel/osrelease`.
2. Tiempo de arranque: cerrado con la caché de directorios de ext4; QEMU/OVMF/KVM
   baja de ~41 s a ~28 s de pared (kernel ~0.25 s, userspace dominante).
3. Instalación completa de `xinstall`: cerrada el 2026-12-17 con validación
   post-instalación y autoinstalación `cidata`, confirmada en la ISO online
   final del 2026-12-20.

Límites de alcance del MVP: los sockets ICMP `SOCK_DGRAM`/`SOCK_RAW` y
`ping_group_range` funcionan; faltan los errores ICMP completos. El DNS externo
no se puede verificar en el entorno; LUKS y el btrfs real (solo sonda de
superbloque aquí) quedan fuera del MVP; systemd mantiene el Warning/taint
old-kernel por la versión numérica `0.1.0` (< 5.14) aunque la identidad sea
Kavrion; polkit y las ACL de journal tienen limitaciones conocidas. El live
Kavrion real con ISO9660, SquashFS, loop, overlay, initramfs live y KBI UEFI
está cerrado y validado en libvirt (`live`, `auto` core e `installed`) con la
ISO final `out/kavrion-live-final65/kavrion-2026.12.20-x86_64.iso` (SHA-256
`616997ff3358909a37fbee90251b6f1ecc8ce667f5e96a9510e171d2924cb665`),
reproducible bit a bit en `out/kavrion-live-final66/`; el sistema instalado
arranca con Kavrion sobre ext4. El E2E interactivo full/Hyprland y el login
gráfico SDDM están validados con `final65`; quedan pendientes el release
firmado y el hardware físico.
