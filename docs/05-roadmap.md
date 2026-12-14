# Próximos pasos

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §límites.

1. Resolución de symlinks en el path walk (límite `MAX_SYMLINKS`), permisos
   POSIX y `mknod` de char/block/socket; los FIFOs, `dirfd`, xattrs, `flock`,
   `readlink` y la creación de enlaces ya están cubiertos entre este crate y
   `kernel`.
2. Permisos POSIX reales (`umask`, comprobación de uid/gid) y `setattr`
   completo; los campos ya se guardan y reportan en tmpfs.
3. Dentry cache y caché de inodos/extents para ext4; hoy cada lectura relee
   metadatos.
4. Compartición de páginas en tmpfs cuando exista invalidación atómica de pins;
   hoy solo los inodos inmutables son `cache_sharable`.
5. btrfs RO: chunk tree, root tree y resolución de subvolúmenes `@`/`@home`.
6. overlay: workdir transaccional, ACLs, opaque dirs, redirect_dir y rename de
   directorios; la unificación de alias lower no copiados también queda
   pendiente. Hoy cubre whiteouts, copy-up de datos/metadatos/xattrs, symlinks,
   hard links y rename de ficheros.
7. procfs: ya cubre `uptime`, `meminfo`, `mounts`, `/proc/<pid>` reales,
   `fd`, `fdinfo` y `self`; faltan `/proc/<pid>/fd/N` con ruta real (hoy
   `file:[N]`), `sysconf`/`sysinfo` e `inotify` nativos. Falta conectar sysfs
   al modelo de dispositivos.
8. devtmpfs con hotplug real: eventos, registro de drivers y
   creación/eliminación de nodos en caliente; los nodos de bloque ya existen y
   son de solo lectura.
9. ext4 RW sin journal ya existe (ADR-0019); faltan journal/replay,
   consistencia ante power-cut y htree. 9p ya es read-write (F3.3-c), pero
   siguen faltando sus xattrs y `mknod` de char/block/socket.
10. Integración `xpm`/`xpm-aur` sobre la escritura real y, más adelante,
    virtio-fs como alternativa a 9p; la deuda de servidor TCP y red externa
    queda en `kernel-tests`.
