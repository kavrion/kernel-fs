# Cómo probar

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §tests.

La suite de host suma **343 tests** (incluidos `lo`/`eth0` en sysfs,
`/proc/<pid>/ns/{mnt,uts}` en procfs, `tty0` en devtmpfs y la caché de
directorios de ext4 en `ext4_fs/dir_cache.rs`).

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```
