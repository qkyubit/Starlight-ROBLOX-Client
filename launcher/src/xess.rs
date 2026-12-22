//! XeSS on demand: Starlight never ships Intel's file. When the player asks for XeSS (Settings or `starlight xess`),
//! this downloads `libxess.dll` (a pinned release from Intel's own GitHub repository, checked by SHA-256) into
//! `<data>/xess`, where the runtime loads it unmodified (runtime/src/pe). By doing so the player accepts Intel's
//! licence (LICENSE.txt, downloaded beside it).

use crate::{Result, dlss, xess_dir};

const BASE: &str = "https://raw.githubusercontent.com/intel/xess/v3.0.2";
const FILES: [(&str, &str); 2] = [
    ("bin/libxess.dll", "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7"),
    ("LICENSE.txt", "784be42c39a4a4d03cf85d88e15e59d75828fca773ce45b8dbfffbd7eaf208df"),
];
pub const LICENSE_URL: &str = "https://github.com/intel/xess/blob/v3.0.2/LICENSE.txt";

pub fn installed() -> bool {
    xess_dir().join("libxess.dll").exists()
}

/// Downloads (or re-checks) Intel's files; `progress` gets one line per step.
pub fn install(progress: &dyn Fn(&str)) -> Result<()> {
    dlss::fetch(&xess_dir(), "Intel", BASE, &FILES, progress)
}
