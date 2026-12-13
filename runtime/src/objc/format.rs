//! printf-style formatting with Foundation's `%@` (an object's -description), for
//! `stringWithFormat:`, `initWithFormat:` and `NSLog`. Variadic entry points come through the
//! crate's `variadic!` trampoline, which hands over a SysV `va_list` read by `VaList`.

use super::foundation::string;
use super::*;

/// The SysV x86-64 va_list: register save area first, then the caller's stack arguments.
#[repr(C)]
pub struct VaList {
    gp_offset: u32,
    fp_offset: u32,
    overflow: *mut u64,
    reg_save: *mut u8,
}

impl VaList {
    pub fn gp(&mut self) -> u64 {
        unsafe {
            if self.gp_offset < 48 {
                let v = *(self.reg_save.add(self.gp_offset as usize) as *const u64);
                self.gp_offset += 8;
                v
            } else {
                let v = *self.overflow;
                self.overflow = self.overflow.add(1);
                v
            }
        }
    }
    pub fn fp(&mut self) -> f64 {
        unsafe {
            if self.fp_offset < 176 {
                let v = *(self.reg_save.add(self.fp_offset as usize) as *const f64);
                self.fp_offset += 16;
                v
            } else {
                let v = *(self.overflow as *const f64);
                self.overflow = self.overflow.add(1);
                v
            }
        }
    }
}

fn c_format_int(spec: &str, v: i64) -> String {
    let fmt = CString::new(spec).unwrap();
    let mut buf = [0u8; 128];
    let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr(), v) };
    String::from_utf8_lossy(&buf[..(n.max(0) as usize).min(127)]).into_owned()
}

fn c_format_float(spec: &str, v: f64) -> String {
    let fmt = CString::new(spec).unwrap();
    let mut buf = [0u8; 512];
    let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr(), v) };
    String::from_utf8_lossy(&buf[..(n.max(0) as usize).min(511)]).into_owned()
}

fn pad(s: String, width: Option<usize>, left: bool) -> String {
    match width {
        Some(w) if s.chars().count() < w => {
            let fill = " ".repeat(w - s.chars().count());
            if left { s + &fill } else { fill + &s }
        }
        _ => s,
    }
}

/// Formats `fmt` with arguments from `args`.
pub fn format(fmt: &str, args: &mut VaList) -> String {
    let mut out = String::new();
    let mut chars = fmt.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        // %[flags][width][.precision][length]conversion
        let mut end = start + 1;
        let bytes = fmt.as_bytes();
        let mut width = None;
        let mut flags = String::new();
        while end < bytes.len() && b"-+ #0'".contains(&bytes[end]) {
            flags.push(bytes[end] as char);
            end += 1;
        }
        let mut width_text = String::new();
        if end < bytes.len() && bytes[end] == b'*' {
            width_text = (args.gp() as i32).to_string();
            end += 1;
        } else {
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                width_text.push(bytes[end] as char);
                end += 1;
            }
        }
        if !width_text.is_empty() {
            width = width_text.trim_start_matches('-').parse().ok();
        }
        let mut precision = String::new();
        if end < bytes.len() && bytes[end] == b'.' {
            precision.push('.');
            end += 1;
            if end < bytes.len() && bytes[end] == b'*' {
                precision.push_str(&(args.gp() as i32).to_string());
                end += 1;
            } else {
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    precision.push(bytes[end] as char);
                    end += 1;
                }
            }
        }
        let mut length = String::new();
        while end < bytes.len() && b"hlqLzjt".contains(&bytes[end]) {
            length.push(bytes[end] as char);
            end += 1;
        }
        let Some(&conv) = bytes.get(end) else { break };
        let left = flags.contains('-');
        let piece = match conv {
            b'%' => "%".into(),
            b'@' => {
                let obj = args.gp() as Id;
                let text = if obj == 0 { "(null)".into() } else { string(msg0(obj, sel!("description"))) };
                pad(text, width, left)
            }
            b's' => {
                let p = args.gp() as *const c_char;
                let text = if p.is_null() { "(null)".into() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() };
                let text = match precision.strip_prefix('.').and_then(|p| p.parse::<usize>().ok()) {
                    Some(n) => text.chars().take(n).collect(),
                    None => text,
                };
                pad(text, width, left)
            }
            b'S' => {
                let p = args.gp() as *const u16;
                let mut v = Vec::new();
                unsafe {
                    while !p.is_null() && *p.add(v.len()) != 0 {
                        v.push(*p.add(v.len()));
                    }
                }
                pad(String::from_utf16_lossy(&v), width, left)
            }
            b'C' | b'c' => pad(char::from_u32(args.gp() as u32).unwrap_or('?').to_string(), width, left),
            b'p' => pad(format!("{:#x}", args.gp()), width, left),
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                let raw = args.gp();
                // Narrow to the argument's declared size before printing.
                let v = match length.as_str() {
                    "hh" => if conv == b'd' || conv == b'i' { raw as i8 as i64 } else { raw as u8 as i64 },
                    "h" => if conv == b'd' || conv == b'i' { raw as i16 as i64 } else { raw as u16 as i64 },
                    "" => if conv == b'd' || conv == b'i' { raw as i32 as i64 } else { raw as u32 as i64 },
                    _ => raw as i64,
                };
                c_format_int(&format!("%{flags}{width_text}{precision}ll{}", conv as char), v)
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                c_format_float(&format!("%{flags}{width_text}{precision}{}", conv as char), args.fp())
            }
            other => format!("%{}", other as char),
        };
        out.push_str(&piece);
        while chars.peek().is_some_and(|&(i, _)| i <= end) {
            chars.next();
        }
    }
    out
}

extern "C" fn v_string_with_format(cls: Id, _: Sel, fmt: Id, args: *mut VaList) -> Id {
    let s = format(&string(fmt), unsafe { &mut *args });
    let obj = create_instance(cls as *mut Class);
    set_state(obj, super::foundation::Str::new(s));
    autorelease(obj)
}
extern "C" fn v_init_with_format(this: Id, _: Sel, fmt: Id, args: *mut VaList) -> Id {
    let s = format(&string(fmt), unsafe { &mut *args });
    set_state(this, super::foundation::Str::new(s));
    this
}
extern "C" fn v_append_format(this: Id, _: Sel, fmt: Id, args: *mut VaList) {
    let s = format(&string(fmt), unsafe { &mut *args });
    if let Some(st) = state::<super::foundation::Str>(this) {
        st.s.push_str(&s);
    }
}
extern "C" fn v_nslog(fmt: Id, args: *mut VaList) {
    let s = format(&string(fmt), unsafe { &mut *args });
    let name = crate::shims::executable_path().to_string_lossy().rsplit('/').next().unwrap_or("guest").to_owned();
    eprintln!("{name}[{}] {s}", std::process::id());
}

variadic!(string_with_format, "3", "rcx", v_string_with_format);
variadic!(init_with_format, "3", "rcx", v_init_with_format);
variadic!(append_format, "3", "rcx", v_append_format);
variadic!(nslog, "1", "rsi", v_nslog);

pub fn install() {
    let string = class_named("NSString").unwrap();
    add_methods(string, [(sel("initWithFormat:"), init_with_format as *const () as usize)]);
    add_methods(unsafe { (*string).isa }, [(sel("stringWithFormat:"), string_with_format as *const () as usize)]);
    add_methods(class_named("NSMutableString").unwrap(), [(sel("appendFormat:"), append_format as *const () as usize)]);
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![("_NSLog", nslog as *const () as usize)]
}

#[cfg(test)]
mod tests {
    use super::super::foundation::nsstring;
    use super::*;

    #[test]
    fn format_with_objects() {
        foundation::init();
        install();
        let pool = pool_push();
        let name = nsstring("Roblox");
        let ns = class_named("NSString").unwrap() as Id;
        let f: extern "C" fn(Id, Sel, Id, ...) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        let fmt = nsstring("%@ v%d.%03u %.2f %s %5s|%-4d|%x %%");
        let s = f(ns, sel("stringWithFormat:"), fmt, name, 0i32, 750u32, 1.23456f64, c"ok".as_ptr(), c"ab".as_ptr(), 7i32, 255i32);
        assert_eq!(string(s), "Roblox v0.750 1.23 ok    ab|7   |ff %");
        pool_pop(pool);
    }
}
