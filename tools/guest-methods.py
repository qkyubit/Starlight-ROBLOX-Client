#!/usr/bin/env python3
"""Name guest code addresses by the Objective-C method that contains them.

Usage: tools/guest-methods.py <RobloxPlayer> 0x100036bc0 0x10003ca82 ...

Crash reports list guest return addresses ("0x1000142a7 (guest)"). This scans the binary for
method_t records (name, types, imp: three pointers) and prints, for each address, the method
whose implementation starts closest below it. Only addresses inside the app's own ObjC code
(the part of __TEXT before __objc_methname) resolve; C++ code shows the nearest method, which is
wrong.
"""
import bisect
import struct
import sys

BASE = 0x1_0000_0000


def main() -> None:
    path, addresses = sys.argv[1], [int(a, 16) for a in sys.argv[2:]]
    data = open(path, "rb").read()

    def cstr(addr: int) -> str:
        off = addr - BASE
        try:
            return data[off:data.index(b"\0", off)].decode(errors="replace")
        except ValueError:
            return "?"

    # __TEXT bounds and the method-name strings section, from the load commands.
    ncmds = struct.unpack_from("<I", data, 16)[0]
    off, text_end, names = 32, BASE, (BASE, BASE)
    for _ in range(ncmds):
        cmd, size = struct.unpack_from("<II", data, off)
        if cmd == 0x19:  # LC_SEGMENT_64
            segname = data[off + 8:off + 24].rstrip(b"\0")
            vmaddr, vmsize = struct.unpack_from("<QQ", data, off + 24)
            nsects = struct.unpack_from("<I", data, off + 64)[0]
            if segname == b"__TEXT":
                text_end = vmaddr + vmsize
                for k in range(nsects):
                    sec = off + 72 + k * 80
                    if data[sec:sec + 16].rstrip(b"\0") == b"__objc_methname":
                        addr, sz = struct.unpack_from("<QQ", data, sec + 32)
                        names = (addr, addr + sz)
        off += size
    methods = {}
    for off in range(0, len(data) - 24, 8):
        name, types, imp = struct.unpack_from("<QQQ", data, off)
        if BASE < imp < names[0] and names[0] <= name < names[1] and BASE < types < text_end:
            methods[imp] = cstr(name)
    starts = sorted(methods)
    for a in addresses:
        i = bisect.bisect_right(starts, a) - 1
        if i < 0:
            print(f"{a:#x}  ?")
        else:
            print(f"{a:#x}  {methods[starts[i]]} +{a - starts[i]:#x}")


if __name__ == "__main__":
    main()
