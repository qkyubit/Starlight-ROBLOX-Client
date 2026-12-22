//! The one Direct3D 12 function XeSS needs on its Vulkan path: reading a serialised root signature (which resources a
//! compute shader binds) out of a shader. The format is documented ("RTS0" part of a DXBC container).

use super::Bytes;
use std::sync::atomic::{AtomicU32, Ordering::*};

type Result<T> = std::result::Result<T, String>;

/// D3D12_ROOT_PARAMETER: type, then a table {count, ranges}, constants {register, space, count} or a descriptor
/// {register, space}, then shader visibility.
#[repr(C)]
struct Parameter {
    kind: u32,
    value: Value,
    visibility: u32,
}
#[repr(C)]
union Value {
    table: (u32, *const Range),
    words: [u32; 4],
}
/// D3D12_DESCRIPTOR_RANGE: type, count, base register, space, offset in the table.
type Range = [u32; 5];
/// D3D12_STATIC_SAMPLER_DESC, stored the way it is in memory.
type Sampler = [u32; 13];

/// D3D12_ROOT_SIGNATURE_DESC.
#[repr(C)]
struct Desc {
    parameter_count: u32,
    parameters: *const Parameter,
    sampler_count: u32,
    samplers: *const Sampler,
    flags: u32,
}

/// ID3D12RootSignatureDeserializer, with what its description points into.
#[repr(C)]
pub struct Deserializer {
    vtable: *const [usize; 4],
    refs: AtomicU32,
    desc: Desc,
    parameters: Vec<Parameter>,
    samplers: Vec<Sampler>,
    ranges: Vec<Vec<Range>>,
}

fn parse(blob: &[u8]) -> Result<Box<Deserializer>> {
    let file = Bytes(blob);
    if file.u32(0)? != u32::from_le_bytes(*b"DXBC") as usize {
        return Err("not a shader container".into());
    }
    let part = (0..file.u32(28)?).map(|i| file.u32(32 + i * 4)).find_map(|at| at.ok().filter(|&at| file.u32(at) == Ok(u32::from_le_bytes(*b"RTS0") as usize)));
    let at = part.ok_or("no root signature")?;
    let data = blob.get(at + 8..at + 8 + file.u32(at + 4)?).ok_or("truncated file")?;
    let b = Bytes(data);
    let word = |at: usize| b.u32(at).map(|v| v as u32);
    let v1_1 = b.u32(0)? >= 2; // ranges then carry flags, which version 1.0's description has no place for
    let count = |n: usize| if n > 1024 { Err(format!("{n} entries")) } else { Ok(n) };
    let (mut parameters, mut ranges) = (Vec::new(), Vec::new());
    for i in 0..count(b.u32(4)?)? {
        let p = b.u32(8)? + i * 12;
        let (kind, visibility, at) = (word(p)?, word(p + 4)?, b.u32(p + 8)?);
        let value = if kind == 0 {
            let (n, first) = (count(b.u32(at)?)?, b.u32(at + 4)?);
            let r = (0..n).map(|j| {
                let r = first + j * if v1_1 { 24 } else { 20 };
                Ok([word(r)?, word(r + 4)?, word(r + 8)?, word(r + 12)?, word(r + if v1_1 { 20 } else { 16 })?])
            }).collect::<Result<Vec<Range>>>()?;
            ranges.push(r);
            Value { table: (n as u32, ranges.last().unwrap().as_ptr()) }
        } else {
            Value { words: [word(at)?, word(at + 4)?, if kind == 1 { word(at + 8)? } else { 0 }, 0] }
        };
        parameters.push(Parameter { kind, value, visibility });
    }
    let samplers = (0..count(b.u32(12)?)?).map(|i| {
        let s = b.u32(16)? + i * 52;
        let mut out = [0; 13];
        for (j, v) in out.iter_mut().enumerate() {
            *v = word(s + j * 4)?;
        }
        Ok(out)
    }).collect::<Result<Vec<Sampler>>>()?;
    let desc = Desc { parameter_count: parameters.len() as u32, parameters: parameters.as_ptr(), sampler_count: samplers.len() as u32, samplers: samplers.as_ptr(), flags: word(20)? };
    Ok(Box::new(Deserializer { vtable: vtable(), refs: AtomicU32::new(1), desc, parameters, samplers, ranges }))
}

fn vtable() -> *const [usize; 4] {
    static V: std::sync::OnceLock<[usize; 4]> = std::sync::OnceLock::new();
    V.get_or_init(|| [query as *const () as usize, add_ref as *const () as usize, release as *const () as usize, description as *const () as usize])
}
extern "win64" fn query(this: *mut Deserializer, _iid: usize, out: *mut *mut Deserializer) -> u32 {
    unsafe {
        add_ref(&*this);
        *out = this;
    }
    0
}
extern "win64" fn add_ref(this: &Deserializer) -> u32 {
    this.refs.fetch_add(1, Relaxed) + 1
}
extern "win64" fn release(this: *mut Deserializer) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, AcqRel) - 1 };
    if left == 0 {
        drop(unsafe { Box::from_raw(this) });
    }
    left
}
extern "win64" fn description(this: &Deserializer) -> *const Desc {
    &this.desc
}

/// D3D12CreateRootSignatureDeserializer.
pub extern "win64" fn create_deserializer(blob: *const u8, size: usize, _iid: usize, out: *mut *mut Deserializer) -> u32 {
    match parse(unsafe { std::slice::from_raw_parts(blob, size) }) {
        Ok(d) => {
            unsafe { *out = Box::into_raw(d) };
            0
        }
        Err(e) => {
            eprintln!("starlight-rt: XeSS: root signature: {e}");
            0x8007_0057 // E_INVALIDARG
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_root_signature() {
        // One table with a UAV range (version 1.1), and four 32-bit constants at b1.
        let rts: Vec<u32> = vec![2, 2, 24, 0, 0, 7, /* parameters */ 0, 5, 48, 1, 0, 56, /* table */ 1, 68, /* constants */ 1, 0, 4,
                                 /* range */ 1, 3, 2, 0, 9, 6];
        let mut words = vec![u32::from_le_bytes(*b"DXBC"), 0, 0, 0, 0, 1, 0, 1, 36, u32::from_le_bytes(*b"RTS0"), rts.len() as u32 * 4];
        words.extend(&rts);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let d = parse(&bytes).unwrap();
        assert_eq!((d.desc.parameter_count, d.desc.sampler_count, d.desc.flags), (2, 0, 7));
        unsafe {
            let (n, r) = d.parameters[0].value.table;
            assert_eq!((n, *r, d.parameters[0].visibility), (1, [1, 3, 2, 0, 6], 5));
            assert_eq!((d.parameters[1].kind, d.parameters[1].value.words), (1, [1, 0, 4, 0]));
        }
        assert_eq!((d.samplers.len(), d.ranges.len(), std::mem::size_of::<Parameter>(), std::mem::size_of::<Desc>()), (0, 1, 32, 40));
        assert!(parse(&bytes[..60]).is_err());
    }
}
