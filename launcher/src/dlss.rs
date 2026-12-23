//! DLSS on demand: Starlight never ships NVIDIA's files. When the player asks for DLSS (Settings or
//! `starlight dlss`), this downloads NVIDIA's DLSS SDK files (a pinned release from NVIDIA's own GitHub repository,
//! checked by SHA-256) into `<data>/dlss` and links the small NGX shim there with the system C compiler. By doing so
//! the player accepts NVIDIA's DLSS SDK license (LICENSE.txt, downloaded beside the files).

use crate::{Result, dlss_dir, run};
use std::fs;
use std::process::Command;

const BASE: &str = "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16";
/// (path in NVIDIA's repository, SHA-256).
const FILES: [(&str, &str); 4] = [
    ("lib/Linux_x86_64/libnvsdk_ngx.a", "d3c50bb0d9624fc35e502a8e929b8fc1e2b505017ebdb84c0d5b627e11a235df"),
    ("lib/Linux_x86_64/rel/libnvidia-ngx-dlss.so.310.9.16", "30982c937afed85c96b8d313323de9a650a2eec6de1bb0f714b21750f4ce98f6"),
    ("lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16", "574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7"),
    ("LICENSE.txt", "d4216e39ebef5f9b50a6712ebb37beeb5379862a67733a9999c651f21592aaf0"),
];
pub const LICENSE_URL: &str = "https://github.com/NVIDIA/DLSS/blob/v310.9.16/LICENSE.txt";

/// The shim the runtime loads (see runtime/src/metal/dlss.rs).
pub fn installed() -> bool {
    dlss_dir().join("libstarlight-ngx.so").exists()
}

/// NVIDIA's frame generation library is there too (downloads from before it was added lack it).
pub fn generates() -> bool {
    installed() && dlss_dir().join("libnvidia-ngx-dlssg.so.310.9.16").exists()
}

fn sha256(path: &std::path::Path) -> Option<String> {
    let out = Command::new("sha256sum").arg(path).output().ok()?;
    String::from_utf8(out.stdout).ok()?.split_whitespace().next().map(str::to_owned)
}

/// Downloads the `files` (path under `base`, SHA-256) that are missing or differ from `vendor` into `dir`.
pub fn fetch(dir: &std::path::Path, vendor: &str, base: &str, files: &[(&str, &str)], progress: &dyn Fn(&str)) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for &(path, hash) in files {
        let name = path.rsplit('/').next().unwrap_or(path);
        let dest = dir.join(name);
        if sha256(&dest).as_deref() == Some(hash) {
            continue;
        }
        progress(&format!("Downloading {name} from {vendor}"));
        let part = dir.join(format!("{name}.part"));
        run(crate::proxy::curl()?.args(["-fL", "--retry", "3", "--max-time", "600", "-o"]).arg(&part).arg(format!("{base}/{path}")))?;
        if sha256(&part).as_deref() != Some(hash) {
            let _ = fs::remove_file(&part);
            return Err(format!("{name}: checksum mismatch (download corrupted or changed upstream)"));
        }
        fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Downloads (or re-checks) NVIDIA's files and links the shim; `progress` gets one line per step.
pub fn install(progress: &dyn Fn(&str)) -> Result<()> {
    let dir = dlss_dir();
    fetch(&dir, "NVIDIA", BASE, &FILES, progress)?;
    progress("Linking the DLSS shim");
    let cc = ["cc", "gcc", "clang"].into_iter().find(|c| Command::new(c).arg("--version").output().is_ok_and(|o| o.status.success()))
        .ok_or("DLSS needs a C compiler to link NVIDIA's library: install gcc (or clang) and try again")?;
    let out = Command::new(cc)
        .current_dir(&dir)
        .args(["-shared", "-o", "libstarlight-ngx.so.part", "-Wl,--whole-archive", "libnvsdk_ngx.a", "-Wl,--no-whole-archive",
               "-lstdc++", "-ldl", "-Wl,--no-undefined"])
        .output()
        .map_err(|e| format!("{cc}: {e}"))?;
    if !out.status.success() {
        return Err(format!("linking the DLSS shim failed (is the C++ standard library installed, e.g. g++?):\n{}",
                           String::from_utf8_lossy(&out.stderr).trim()));
    }
    fs::rename(dir.join("libstarlight-ngx.so.part"), dir.join("libstarlight-ngx.so")).map_err(|e| e.to_string())?;
    Ok(())
}
