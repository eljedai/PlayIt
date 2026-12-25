#!/usr/bin/env python3
"""Empaqueta dependencias ELF declaradas con ruta absoluta (p. ej. /usr/lib/libmujs.so).

linuxdeploy copia las bibliotecas encontradas por ldd, pero deja sin copiar las
entradas DT_NEEDED que llevan ruta absoluta. Este script recorre los ELF del
AppDir, copia esas bibliotecas a usr/lib y reescribe la entrada a su nombre de
archivo para que se resuelva desde el propio AppDir.
"""

import os
import shutil
import struct
import sys


def dynamic_needed_strings(data: bytearray, path: str):
    """Devuelve [(offset_en_fichero, bytes_del_nombre)] de las DT_NEEDED."""
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        return []

    e_phoff = struct.unpack_from("<Q", data, 0x20)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 0x36)

    segments = []
    dyn = None
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        p_type = struct.unpack_from("<I", data, off)[0]
        if p_type == 1:  # PT_LOAD
            p_offset, p_vaddr, _p_paddr, p_filesz = struct.unpack_from("<QQQQ", data, off + 8)
            segments.append((p_offset, p_vaddr, p_filesz))
        elif p_type == 2:  # PT_DYNAMIC
            p_offset, _p_vaddr, _p_paddr, p_filesz = struct.unpack_from("<QQQQ", data, off + 8)
            dyn = (p_offset, p_filesz)

    if dyn is None:
        return []

    needed = []
    strtab_vaddr = None
    dyn_off, dyn_size = dyn
    for off in range(dyn_off, dyn_off + dyn_size, 16):
        tag, val = struct.unpack_from("<QQ", data, off)
        if tag == 0:
            break
        if tag == 1:  # DT_NEEDED
            needed.append(val)
        elif tag == 5:  # DT_STRTAB
            strtab_vaddr = val

    if strtab_vaddr is None or not needed:
        return []

    strtab_off = None
    for p_offset, p_vaddr, p_filesz in segments:
        if p_vaddr <= strtab_vaddr < p_vaddr + p_filesz:
            strtab_off = p_offset + (strtab_vaddr - p_vaddr)
            break
    if strtab_off is None:
        return []

    result = []
    for name_off in needed:
        start = strtab_off + name_off
        end = data.find(b"\0", start)
        if end == -1:
            continue
        result.append((start, end, bytes(data[start:end])))
    return result


def bundle(appdir: str) -> None:
    libdir = os.path.join(appdir, "usr", "lib")
    sysroot = os.environ.get("PLAYIT_SYSROOT", "")
    os.makedirs(libdir, exist_ok=True)
    seen = set()

    for root, _dirs, files in os.walk(appdir):
        for name in files:
            path = os.path.join(root, name)
            if os.path.islink(path) or not os.path.isfile(path):
                continue
            real = os.path.realpath(path)
            if real in seen:
                continue
            seen.add(real)

            with open(path, "rb") as f:
                data = bytearray(f.read())
            if data[:4] != b"\x7fELF":
                continue

            changed = False
            for start, end, dep in dynamic_needed_strings(data, path):
                if not dep.startswith(b"/"):
                    continue

                abs_path = dep.decode()
                src = os.path.join(sysroot, abs_path.lstrip("/")) if sysroot else abs_path
                base = dep.rsplit(b"/", 1)[-1]
                if not base:
                    continue
                if not os.path.exists(src):
                    sys.exit(f"error: no se encontró {src} (dependencia absoluta de {path})")
                if len(base) > end - start:
                    sys.exit(f"error: nombre demasiado largo al parchear {path}: {abs_path}")

                dst = os.path.join(libdir, base.decode())
                if not os.path.exists(dst):
                    shutil.copy2(src, dst, follow_symlinks=True)
                    os.chmod(dst, 0o755)
                    print(f"Empaquetando {abs_path} -> {os.path.relpath(dst, appdir)}")

                # Misma longitud total (relleno con NUL) para no mover el .dynstr.
                data[start:end] = base + b"\0" * (end - start - len(base))
                print(f"Parcheando {os.path.relpath(path, appdir)}: {abs_path} -> {base.decode()}")
                changed = True

            if changed:
                with open(path, "wb") as f:
                    f.write(data)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(f"uso: {sys.argv[0]} <AppDir>")
    bundle(sys.argv[1])
