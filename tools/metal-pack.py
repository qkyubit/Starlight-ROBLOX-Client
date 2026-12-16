#!/usr/bin/env python3
"""Extract Roblox's Metal shader pack and count the AIR features it uses.

  tools/metal-pack.py extract <shaders_metal_osx.pack> <outdir>   # outdir/NNNN.bc (then: llvm-dis outdir/*.bc)
  tools/metal-pack.py census <outdir>                              # needs the .ll files from llvm-dis

Pack layout: "RBXS" header, a name index, then one "MTLB" metallib per shader. A metallib's total size is the
u64 at +16; inside it the AIR module is LLVM bitcode in a 0x0B17C0DE wrapper (magic, version, offset, size, cpu).
"""
import collections
import glob
import os
import re
import struct
import sys


def extract(pack, out):
    d = open(pack, 'rb').read()
    os.makedirs(out, exist_ok=True)
    i = n = 0
    while (i := d.find(b'MTLB', i)) >= 0:
        lib = d[i:i + struct.unpack_from('<Q', d, i + 16)[0]]
        w = lib.find(b'\xde\xc0\x17\x0b')
        if w < 0:
            sys.exit(f'no bitcode wrapper in metallib at {i:#x}')
        _, _, off, size, _ = struct.unpack_from('<5I', lib, w)
        open(f'{out}/{n:04d}.bc', 'wb').write(lib[w + off:w + off + size])
        n += 1
        i += len(lib)
    print(n, 'modules')


def census(out):
    intr, stages, attrs = collections.Counter(), collections.Counter(), collections.Counter()
    files = glob.glob(f'{out}/*.ll')
    for f in files:
        t = open(f).read()
        stages.update(m for m in ('air.vertex', 'air.fragment', 'air.kernel') if f'!{m}' in t)
        for m in set(re.findall(r'declare [^@]*@((?:air|llvm)\.[A-Za-z0-9_.]+)', t)):
            intr[re.sub(r'\.(v\d+)?[fiu](8|16|32|64)$', '', m)] += 1
        attrs.update(set(re.findall(r'!"(air\.[a-z_]+)"', t)))
    print(len(files), 'modules', dict(stages))
    for name, c in (('intrinsics', intr), ('argument attributes', attrs)):
        print(f'{name} ({len(c)}):')
        for k, v in c.most_common():
            print(f'{v:6} {k}')


if __name__ == '__main__':
    {'extract': lambda: extract(sys.argv[2], sys.argv[3]), 'census': lambda: census(sys.argv[2])}[sys.argv[1]]()
