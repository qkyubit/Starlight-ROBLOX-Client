//! Thin x86-64 Mach-O parsing: segments, sections, linked dylibs, entry point and the
//! classic dyld rebase/bind opcode streams (LC_DYLD_INFO). No chained fixups: the
//! Roblox player targets macOS 10.10 and uses only the classic format.

pub type Result<T> = std::result::Result<T, String>;

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;

const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_DYLIB: u32 = 0xC;
const LC_LAZY_LOAD_DYLIB: u32 = 0x20;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_REEXPORT_DYLIB: u32 = 0x8000_001F;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;
const LC_DYLD_INFO: u32 = 0x22;
const LC_DYLD_INFO_ONLY: u32 = 0x8000_0022;
const LC_MAIN: u32 = 0x8000_0028;
const LC_ID_DYLIB: u32 = 0xD;

pub struct Section {
    pub segname: String,
    pub name: String,
    pub addr: u64,
    pub size: u64,
    pub offset: u32,
    pub flags: u32,
}

pub struct Segment {
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub fileoff: u64,
    pub filesize: u64,
    pub maxprot: u32,
    pub initprot: u32,
    pub sections: Vec<Section>,
}

pub struct Dylib {
    pub path: String,
    pub weak: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BindKind {
    Normal,
    Weak,
    Lazy,
}

/// Library ordinal of a bind: 1-based index into `Image::dylibs`, or a special value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Ordinal {
    Dylib(u32),
    SelfImage,
    MainExecutable,
    FlatLookup,
    WeakLookup,
}

#[derive(Debug, PartialEq)]
pub struct Bind {
    pub kind: BindKind,
    pub segment: usize,
    pub offset: u64,
    pub ordinal: Ordinal,
    pub symbol: String,
    pub addend: i64,
    /// Missing symbol resolves to null instead of failing the load.
    pub weak_import: bool,
}

/// A pointer to slide: `segment` index and offset inside it.
#[derive(Debug, PartialEq)]
pub struct Rebase {
    pub segment: usize,
    pub offset: u64,
}

pub struct Image<'a> {
    pub data: &'a [u8],
    pub segments: Vec<Segment>,
    pub dylibs: Vec<Dylib>,
    /// LC_MAIN entry, as a file offset of __TEXT.
    pub entry_offset: Option<u64>,
    /// LC_ID_DYLIB install name (dylibs only).
    pub install_name: Option<String>,
    dyld_info: Option<[u32; 10]>,
}

fn u32_at(d: &[u8], off: usize) -> Result<u32> {
    d.get(off..off + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| format!("read past end at {off:#x}"))
}

fn u64_at(d: &[u8], off: usize) -> Result<u64> {
    d.get(off..off + 8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| format!("read past end at {off:#x}"))
}

fn name16(d: &[u8], off: usize) -> Result<String> {
    let b = d.get(off..off + 16).ok_or("name past end")?;
    let end = b.iter().position(|&c| c == 0).unwrap_or(16);
    Ok(String::from_utf8_lossy(&b[..end]).into_owned())
}

fn cstr(d: &[u8], off: usize) -> Result<(String, usize)> {
    let rest = d.get(off..).ok_or("string past end")?;
    let len = rest.iter().position(|&c| c == 0).ok_or("unterminated string")?;
    Ok((String::from_utf8_lossy(&rest[..len]).into_owned(), off + len + 1))
}

fn uleb(d: &[u8], i: &mut usize) -> Result<u64> {
    let (mut v, mut shift) = (0u64, 0u32);
    loop {
        let b = *d.get(*i).ok_or("uleb past end")?;
        *i += 1;
        if shift < 64 {
            v |= u64::from(b & 0x7F) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
}

fn sleb(d: &[u8], i: &mut usize) -> Result<i64> {
    let (mut v, mut shift) = (0i64, 0u32);
    loop {
        let b = *d.get(*i).ok_or("sleb past end")?;
        *i += 1;
        if shift < 64 {
            v |= i64::from(b & 0x7F) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 64 && b & 0x40 != 0 {
                v |= -1i64 << shift;
            }
            return Ok(v);
        }
    }
}

/// Where the x86_64 part of a universal ("fat") file is; a thin file is all of it.
pub fn slice(d: &[u8]) -> Result<std::ops::Range<usize>> {
    let be = |off: usize| u32_at(d, off).map(u32::swap_bytes);
    if be(0)? != 0xCAFE_BABE {
        return Ok(0..d.len());
    }
    for i in 0..be(4)? as usize {
        let arch = 8 + i * 20;
        if be(arch)? == CPU_TYPE_X86_64 {
            let start = be(arch + 8)? as usize;
            let range = start..start + be(arch + 12)? as usize;
            return if range.end <= d.len() { Ok(range) } else { Err("universal file cut short".into()) };
        }
    }
    Err("universal file without x86_64 code".into())
}

impl<'a> Image<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        if u32_at(data, 0)? != MH_MAGIC_64 {
            return Err("not a 64-bit Mach-O".into());
        }
        if u32_at(data, 4)? != CPU_TYPE_X86_64 {
            return Err("not an x86_64 Mach-O".into());
        }
        let ncmds = u32_at(data, 16)?;
        let (mut segments, mut dylibs) = (Vec::new(), Vec::new());
        let (mut entry_offset, mut dyld_info, mut install_name) = (None, None, None);
        let mut off = 32usize;
        for _ in 0..ncmds {
            let (cmd, size) = (u32_at(data, off)?, u32_at(data, off + 4)? as usize);
            if size < 8 {
                return Err(format!("bad load command size at {off:#x}"));
            }
            match cmd {
                LC_SEGMENT_64 => {
                    let nsects = u32_at(data, off + 64)?;
                    let sections = (0..nsects as usize)
                        .map(|i| {
                            let s = off + 72 + i * 80;
                            Ok(Section {
                                name: name16(data, s)?,
                                segname: name16(data, s + 16)?,
                                addr: u64_at(data, s + 32)?,
                                size: u64_at(data, s + 40)?,
                                offset: u32_at(data, s + 48)?,
                                flags: u32_at(data, s + 64)?,
                            })
                        })
                        .collect::<Result<_>>()?;
                    segments.push(Segment {
                        name: name16(data, off + 8)?,
                        vmaddr: u64_at(data, off + 24)?,
                        vmsize: u64_at(data, off + 32)?,
                        fileoff: u64_at(data, off + 40)?,
                        filesize: u64_at(data, off + 48)?,
                        maxprot: u32_at(data, off + 56)?,
                        initprot: u32_at(data, off + 60)?,
                        sections,
                    });
                }
                LC_LOAD_DYLIB | LC_LAZY_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB
                | LC_LOAD_UPWARD_DYLIB => {
                    let name_off = u32_at(data, off + 8)? as usize;
                    dylibs.push(Dylib {
                        path: cstr(data, off + name_off)?.0,
                        weak: cmd == LC_LOAD_WEAK_DYLIB,
                    });
                }
                LC_DYLD_INFO | LC_DYLD_INFO_ONLY => {
                    let mut v = [0u32; 10];
                    for (i, x) in v.iter_mut().enumerate() {
                        *x = u32_at(data, off + 8 + i * 4)?;
                    }
                    dyld_info = Some(v);
                }
                LC_MAIN => entry_offset = Some(u64_at(data, off + 8)?),
                LC_ID_DYLIB => install_name = Some(cstr(data, off + u32_at(data, off + 8)? as usize)?.0),
                _ => {}
            }
            off += size;
        }
        Ok(Image { data, segments, dylibs, entry_offset, install_name, dyld_info })
    }

    fn info_slice(&self, index: usize) -> Result<&'a [u8]> {
        let Some(info) = self.dyld_info else { return Ok(&[]) };
        let (off, size) = (info[index * 2] as usize, info[index * 2 + 1] as usize);
        self.data.get(off..off + size).ok_or_else(|| "dyld info past end of file".into())
    }

    pub fn rebases(&self) -> Result<Vec<Rebase>> {
        parse_rebases(self.info_slice(0)?, self.segments.len())
    }

    /// Every bind of the bind, weak-bind and lazy-bind streams, in that order.
    pub fn binds(&self) -> Result<Vec<Bind>> {
        let mut out = Vec::new();
        for (index, kind) in [(1, BindKind::Normal), (2, BindKind::Weak), (3, BindKind::Lazy)] {
            parse_binds(self.info_slice(index)?, kind, self.segments.len(), &mut out)?;
        }
        Ok(out)
    }

    /// Exported symbols from the export trie, by name.
    pub fn exports(&self) -> Result<Vec<Export>> {
        let trie = self.info_slice(4)?;
        let mut out = Vec::new();
        if !trie.is_empty() {
            walk_trie(trie, 0, &mut Vec::new(), &mut out, 0)?;
        }
        Ok(out)
    }

    /// Short library name for an ordinal: "libSystem.B.dylib", "AppKit", ...
    pub fn library_name(&self, ordinal: Ordinal) -> &str {
        match ordinal {
            Ordinal::Dylib(n) => self
                .dylibs
                .get((n as usize).wrapping_sub(1))
                .map_or("?", |d| d.path.rsplit('/').next().unwrap_or(&d.path)),
            Ordinal::SelfImage => "self",
            Ordinal::MainExecutable => "main",
            Ordinal::FlatLookup => "flat",
            Ordinal::WeakLookup => "weak",
        }
    }
}

/// One export-trie entry. `offset` is relative to the image's mach header.
#[derive(Debug, PartialEq)]
pub struct Export {
    pub name: String,
    pub offset: u64,
    pub weak: bool,
    /// Re-exports and stub-and-resolver entries have no plain address.
    pub plain: bool,
}

const EXPORT_KIND_MASK: u64 = 3;
const EXPORT_WEAK: u64 = 4;
const EXPORT_REEXPORT: u64 = 8;
const EXPORT_RESOLVER: u64 = 0x10;

fn walk_trie(t: &[u8], node: usize, prefix: &mut Vec<u8>, out: &mut Vec<Export>, depth: u32) -> Result<()> {
    if depth > 128 {
        return Err("export trie too deep".into());
    }
    let mut i = node;
    let terminal = uleb(t, &mut i)? as usize;
    let children_at = i + terminal;
    if terminal > 0 {
        let flags = uleb(t, &mut i)?;
        let plain = flags & (EXPORT_REEXPORT | EXPORT_RESOLVER) == 0 && flags & EXPORT_KIND_MASK != 2;
        let offset = if flags & EXPORT_REEXPORT != 0 { 0 } else { uleb(t, &mut i)? };
        out.push(Export { name: String::from_utf8_lossy(prefix).into_owned(), offset, weak: flags & EXPORT_WEAK != 0, plain });
    }
    let mut i = children_at;
    let count = *t.get(i).ok_or("export trie past end")?;
    i += 1;
    for _ in 0..count {
        let end = t.get(i..).and_then(|r| r.iter().position(|&c| c == 0)).ok_or("bad trie edge")?;
        let edge = t[i..i + end].to_vec();
        i += end + 1;
        let child = uleb(t, &mut i)? as usize;
        let len = prefix.len();
        prefix.extend_from_slice(&edge);
        walk_trie(t, child, prefix, out, depth + 1)?;
        prefix.truncate(len);
    }
    Ok(())
}

fn check_segment(seg: usize, nsegs: usize) -> Result<usize> {
    if seg < nsegs { Ok(seg) } else { Err(format!("segment index {seg} out of range")) }
}

fn parse_rebases(d: &[u8], nsegs: usize) -> Result<Vec<Rebase>> {
    let (mut out, mut i, mut seg, mut addr) = (Vec::new(), 0usize, 0usize, 0u64);
    while i < d.len() {
        let (op, imm) = (d[i] & 0xF0, d[i] & 0x0F);
        i += 1;
        let mut emit = |times: u64, step: u64, addr: &mut u64| -> Result<()> {
            check_segment(seg, nsegs)?;
            for _ in 0..times {
                out.push(Rebase { segment: seg, offset: *addr });
                *addr = addr.wrapping_add(step);
            }
            Ok(())
        };
        match op {
            0x00 => break,
            0x10 => {} // type: only pointers on x86-64
            0x20 => {
                seg = imm as usize;
                addr = uleb(d, &mut i)?;
            }
            0x30 => addr = addr.wrapping_add(uleb(d, &mut i)?),
            0x40 => addr = addr.wrapping_add(u64::from(imm) * 8),
            0x50 => emit(u64::from(imm), 8, &mut addr)?,
            0x60 => {
                let n = uleb(d, &mut i)?;
                emit(n, 8, &mut addr)?;
            }
            0x70 => {
                let skip = uleb(d, &mut i)?;
                emit(1, skip.wrapping_add(8), &mut addr)?;
            }
            0x80 => {
                let n = uleb(d, &mut i)?;
                let skip = uleb(d, &mut i)?;
                emit(n, skip.wrapping_add(8), &mut addr)?;
            }
            _ => return Err(format!("unknown rebase opcode {op:#x}")),
        }
    }
    Ok(out)
}

fn parse_binds(d: &[u8], kind: BindKind, nsegs: usize, out: &mut Vec<Bind>) -> Result<()> {
    let mut i = 0usize;
    let (mut seg, mut addr, mut addend) = (0usize, 0u64, 0i64);
    let mut ordinal = if kind == BindKind::Weak { Ordinal::WeakLookup } else { Ordinal::SelfImage };
    let (mut symbol, mut weak_import) = (String::new(), false);
    while i < d.len() {
        let (op, imm) = (d[i] & 0xF0, d[i] & 0x0F);
        i += 1;
        let mut emit = |times: u64, step: u64, addr: &mut u64| -> Result<()> {
            check_segment(seg, nsegs)?;
            for _ in 0..times {
                out.push(Bind {
                    kind,
                    segment: seg,
                    offset: *addr,
                    ordinal,
                    symbol: symbol.clone(),
                    addend,
                    weak_import,
                });
                *addr = addr.wrapping_add(step);
            }
            Ok(())
        };
        match op {
            // Lazy stream: entries are separated by DONE, so keep going.
            0x00 if kind == BindKind::Lazy => {}
            0x00 => break,
            0x10 => ordinal = Ordinal::Dylib(u32::from(imm)),
            0x20 => ordinal = Ordinal::Dylib(uleb(d, &mut i)? as u32),
            0x30 => {
                ordinal = match imm {
                    0 => Ordinal::SelfImage,
                    0xF => Ordinal::MainExecutable,
                    0xE => Ordinal::FlatLookup,
                    0xD => Ordinal::WeakLookup,
                    _ => return Err(format!("unknown special dylib ordinal {imm:#x}")),
                }
            }
            0x40 => {
                let (s, next) = cstr(d, i)?;
                (symbol, i, weak_import) = (s, next, imm & 1 != 0);
            }
            0x50 => {} // type: only pointers on x86-64
            0x60 => addend = sleb(d, &mut i)?,
            0x70 => {
                seg = imm as usize;
                addr = uleb(d, &mut i)?;
            }
            0x80 => addr = addr.wrapping_add(uleb(d, &mut i)?),
            0x90 => emit(1, 8, &mut addr)?,
            0xA0 => {
                let skip = uleb(d, &mut i)?;
                emit(1, skip.wrapping_add(8), &mut addr)?;
            }
            0xB0 => emit(1, u64::from(imm) * 8 + 8, &mut addr)?,
            0xC0 => {
                let n = uleb(d, &mut i)?;
                let skip = uleb(d, &mut i)?;
                emit(n, skip.wrapping_add(8), &mut addr)?;
            }
            _ => return Err(format!("unknown bind opcode {op:#x}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_of_a_universal_file() {
        let be = |v: &[u32]| v.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        // Two parts: arm64 at 64, x86_64 at 96, each 32 bytes.
        let mut fat = be(&[0xCAFE_BABE, 2, 0x0100_000C, 0, 64, 32, 0, CPU_TYPE_X86_64, 3, 96, 32, 0]);
        fat.resize(128, 0);
        assert_eq!(slice(&fat).unwrap(), 96..128);
        assert!(slice(&fat[..120]).is_err(), "cut short");
        assert_eq!(slice(&[0u8; 40]).unwrap(), 0..40, "a thin file is all of it");
    }
    #[test]
    fn bind_and_rebase_streams() {
        // ordinal 2, symbol "_foo" weak-import, segment 1 offset 0x10, bind x3 skipping 8, done.
        let binds = [0x12, 0x41, b'_', b'f', b'o', b'o', 0, 0x71, 0x10, 0xC0, 3, 8, 0x00];
        let mut out = Vec::new();
        parse_binds(&binds, BindKind::Normal, 2, &mut out).unwrap();
        let offsets: Vec<u64> = out.iter().map(|b| b.offset).collect();
        assert_eq!(offsets, [0x10, 0x20, 0x30]);
        assert!(out.iter().all(|b| b.ordinal == Ordinal::Dylib(2) && b.weak_import && b.symbol == "_foo"));

        // segment 1 offset 0x8, rebase x2, add 0x10 scaled imm (2*8), rebase once.
        let rebases = [0x21, 0x08, 0x52, 0x42, 0x51, 0x00];
        let r = parse_rebases(&rebases, 2).unwrap();
        assert_eq!(r.iter().map(|r| r.offset).collect::<Vec<_>>(), [0x8, 0x10, 0x28]);

        assert!(parse_rebases(&[0x25, 0x00, 0x51], 2).is_err(), "segment out of range");

        // Trie: root -> "_a" (terminal: flags 0, offset 0x10) and "_bc" (weak, offset 0x20).
        let trie = [
            0, 2, b'_', b'a', 0, 11, b'_', b'b', b'c', 0, 15, // root: no terminal, 2 children
            2, 0, 0x10, 0, // "_a"
            2, 4, 0x20, 0, // "_bc"
        ];
        let mut out = Vec::new();
        walk_trie(&trie, 0, &mut Vec::new(), &mut out, 0).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].name.as_str(), out[0].offset, out[0].weak), ("_a", 0x10, false));
        assert_eq!((out[1].name.as_str(), out[1].offset, out[1].weak), ("_bc", 0x20, true));
        let mut i = 0;
        assert_eq!(sleb(&[0x7F], &mut i).unwrap(), -1);
    }
}
