//! Encryption for a profile's login while it has a password: AES-256-GCM, with a key derived from the password by scrypt.
//! OpenSSL's libcrypto does the work (dlopen'd; curl, which the launcher needs anyway, brings it). The launcher and the
//! runtime both compile this file: Roblox's login is never written to disk in the clear while the profile is locked.

use std::ffi::{c_char, c_int, c_void};

pub type Key = [u8; 32];
/// How an encrypted file starts: this, a 12-byte nonce, the data, a 16-byte tag.
const MAGIC: &[u8] = b"STARLIGHT-LOCKED-1\n";
/// scrypt's cost for new passwords: 128 MiB of memory and about a third of a second for each guess.
pub const COST: u64 = 1 << 17;

type P = *mut c_void;
macro_rules! api {
    ($($name:ident: fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Api { $($name: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
        fn load(lib: P) -> Option<Api> {
            Some(Api { $($name: unsafe {
                let f = libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast());
                if f.is_null() { return None }
                std::mem::transmute::<P, unsafe extern "C" fn($($a),*) $(-> $r)?>(f)
            },)* })
        }
    };
}
api! {
    EVP_PBE_scrypt: fn(*const c_char, usize, *const u8, usize, u64, u64, u64, u64, *mut u8, usize) -> c_int;
    EVP_CIPHER_CTX_new: fn() -> P;
    EVP_CIPHER_CTX_free: fn(P);
    EVP_CIPHER_CTX_ctrl: fn(P, c_int, c_int, P) -> c_int;
    EVP_aes_256_gcm: fn() -> P;
    EVP_CipherInit_ex: fn(P, P, P, *const u8, *const u8, c_int) -> c_int;
    EVP_CipherUpdate: fn(P, *mut u8, *mut c_int, *const u8, c_int) -> c_int;
    EVP_CipherFinal_ex: fn(P, *mut u8, *mut c_int) -> c_int;
}
fn api() -> Result<&'static Api, String> {
    static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        let lib = [c"libcrypto.so.3", c"libcrypto.so.4"].iter().map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }).find(|l| !l.is_null())?;
        load(lib)
    })
    .as_ref()
    .ok_or_else(|| "passwords need OpenSSL 3 or newer (libcrypto), which is missing".into())
}

pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0; N];
    let n = unsafe { libc::getrandom(out.as_mut_ptr().cast(), N, 0) };
    if n == N as isize { Ok(out) } else { Err("the system gave no random numbers".into()) }
}

pub fn derive(password: &str, salt: &[u8], cost: u64) -> Result<Key, String> {
    let mut key = [0; 32];
    // The last limit is scrypt's memory: 128 * r (8) * cost, with room to spare.
    let ok = unsafe { (api()?.EVP_PBE_scrypt)(password.as_ptr().cast(), password.len(), salt.as_ptr(), salt.len(), cost, 8, 1, 2048 * cost + (1 << 20), key.as_mut_ptr(), key.len()) };
    if ok == 1 { Ok(key) } else { Err("the password could not be processed (not enough memory?)".into()) }
}

/// One run of the cipher; `what` (what the data is) is bound to it, so that one file cannot pass for another. Decrypting
/// with the wrong key, or data that was changed, gives None.
fn cipher(encrypt: bool, key: &Key, nonce: &[u8], what: &str, data: &[u8], tag: &mut [u8; 16]) -> Result<Option<Vec<u8>>, String> {
    let a = api()?;
    let mut out = vec![0; data.len() + 16];
    let (mut n, mut last) = (0, 0);
    let null = std::ptr::null_mut();
    unsafe {
        let ctx = (a.EVP_CIPHER_CTX_new)();
        if ctx.is_null() {
            return Err("OpenSSL has no memory".into());
        }
        let ok = (a.EVP_CipherInit_ex)(ctx, (a.EVP_aes_256_gcm)(), null, key.as_ptr(), nonce.as_ptr(), encrypt as c_int) == 1
            && (a.EVP_CipherUpdate)(ctx, null.cast(), &mut n, what.as_ptr(), what.len() as c_int) == 1
            && (a.EVP_CipherUpdate)(ctx, out.as_mut_ptr(), &mut n, data.as_ptr(), data.len() as c_int) == 1
            && (encrypt || (a.EVP_CIPHER_CTX_ctrl)(ctx, 0x11, 16, tag.as_mut_ptr().cast()) == 1) // the tag to check
            && (a.EVP_CipherFinal_ex)(ctx, out.as_mut_ptr().add(n as usize), &mut last) == 1
            && (!encrypt || (a.EVP_CIPHER_CTX_ctrl)(ctx, 0x10, 16, tag.as_mut_ptr().cast()) == 1); // the tag to keep
        (a.EVP_CIPHER_CTX_free)(ctx);
        out.truncate((n + last) as usize);
        Ok(ok.then_some(out))
    }
}

pub fn is_sealed(data: &[u8]) -> bool {
    data.starts_with(MAGIC)
}
pub fn seal(key: &Key, what: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let nonce: [u8; 12] = random()?;
    let mut tag = [0; 16];
    let sealed = cipher(true, key, &nonce, what, data, &mut tag)?.ok_or("encryption failed")?;
    Ok([MAGIC, &nonce, &sealed, &tag].concat())
}
/// The data in the clear; None with the wrong key, or if it was changed.
pub fn open(key: &Key, what: &str, sealed: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let Some((nonce, rest)) = sealed.strip_prefix(MAGIC).and_then(|r| r.split_at_checked(12)) else { return Ok(None) };
    let Some((data, tag)) = rest.split_last_chunk::<16>() else { return Ok(None) };
    cipher(false, key, nonce, what, data, &mut tag.to_owned())
}

/// Replaces a file that only its owner may read. The temporary name holds the process, because two games may share a login.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seals_and_opens() {
        // RFC 7914's test vector with this r and p would need its own cost, so: the same password gives the same key, others do not.
        let key = derive("correct horse", b"salt", 1024).unwrap();
        assert!(key == derive("correct horse", b"salt", 1024).unwrap() && key != derive("correct horse", b"tlas", 1024).unwrap());
        assert_ne!(key, derive("correct horsf", b"salt", 1024).unwrap());
        for data in [&b""[..], b"token", &[7; 5000]] {
            let sealed = seal(&key, "cookies", data).unwrap();
            assert!(is_sealed(&sealed) && (data.is_empty() || !sealed.windows(data.len()).any(|w| w == data)));
            assert_eq!(open(&key, "cookies", &sealed).unwrap().as_deref(), Some(data));
            assert_eq!(open(&key, "keychain", &sealed).unwrap(), None, "another file's data");
            assert_eq!(open(&[1; 32], "cookies", &sealed).unwrap(), None, "another key");
            for i in [MAGIC.len(), sealed.len() - 1] {
                let mut bad = sealed.clone();
                bad[i] ^= 1;
                assert_eq!(open(&key, "cookies", &bad).unwrap(), None, "changed at {i}");
            }
            assert_eq!(open(&key, "cookies", &sealed[..MAGIC.len() + 20]).unwrap(), None, "cut short");
        }
        assert_ne!(seal(&key, "a", b"x").unwrap(), seal(&key, "a", b"x").unwrap(), "a new nonce each time");
    }
}
