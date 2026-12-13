# usage: tools/dis.py <macho> <start-hex> <end-hex> [binds.txt from starlight-rt --binds]
# Disassembles a guest code range with objdump, naming rip-relative refs (selectors, cstrings,
# CFStrings, sections) and binds/stub calls.
import struct, subprocess, sys, re, tempfile
path, start, end = sys.argv[1], int(sys.argv[2], 16), int(sys.argv[3], 16)
d = open(path, 'rb').read()
ncmds = struct.unpack_from('<I', d, 16)[0]
off = 32; secs = []
for _ in range(ncmds):
    cmd, size = struct.unpack_from('<II', d, off)
    if cmd == 0x19:
        nsect = struct.unpack_from('<I', d, off + 64)[0]
        for i in range(nsect):
            so = off + 72 + i * 80
            sect = d[so:so+16].rstrip(b'\0').decode(); seg = d[so+16:so+32].rstrip(b'\0').decode()
            addr, sz, fo = struct.unpack_from('<QQI', d, so + 32)
            secs.append((seg, sect, addr, sz, fo))
    off += size
def sec(a):
    for s in secs:
        if s[2] <= a < s[2] + s[3]: return s
def rd(a, n):
    s = sec(a); return d[s[4] + a - s[2]: s[4] + a - s[2] + n] if s and s[4] else None
def cstr(a):
    s = sec(a)
    if not s or not s[4]: return None
    o = s[4] + a - s[2]; e = d.index(b'\0', o); return d[o:e].decode(errors='replace')
binds = {}
try:
    for line in open(sys.argv[4]):
        a, n = line.split(None, 1); binds[int(a, 16)] = n.strip()
except Exception: pass
def name(a):
    s = sec(a)
    if not s: return None
    if a in binds: return 'bind:' + binds[a]
    if s[1] == '__objc_selrefs':
        p = struct.unpack('<Q', rd(a, 8))[0] & ((1 << 48) - 1); return 'sel:' + str(cstr(p))
    if s[1] in ('__cstring', '__objc_methname', '__objc_classname'): return repr(cstr(a))
    if s[1] == '__cfstring':
        p = struct.unpack('<Q', rd(a + 16, 8))[0] & ((1 << 48) - 1); return 'cf:' + repr(cstr(p))
    return s[1]
t = sec(start)
tmp = tempfile.NamedTemporaryFile(suffix='.bin')
code = d[t[4] + start - t[2]: t[4] + end - t[2]]
tmp.write(code); tmp.flush()
out = subprocess.run(['objdump', '-D', '-b', 'binary', '-mi386:x86-64', '--adjust-vma=%#x' % start, tmp.name], capture_output=True, text=True).stdout
for l in out.splitlines():
    m = re.search(r'#\s*(0x[0-9a-f]+)', l)
    extra = ''
    if m:
        n = name(int(m.group(1), 16)); extra = '   ; ' + str(n) if n else ''
    m2 = re.search(r'call\s+(0x[0-9a-f]+)', l)
    if m2:
        a = int(m2.group(1), 16); s = sec(a)
        if s and s[1] == '__stubs':
            # stub: jmp *rip+disp
            b = rd(a, 6); disp = struct.unpack('<i', b[2:6])[0]; slot = a + 6 + disp
            extra = '   ; ' + binds.get(slot, '?stub %#x' % slot)
    print(re.sub(r'^\s*([0-9a-f]+):\t(?:[0-9a-f]{2} )+\s*\t?', r'\1: ', l) + extra)
