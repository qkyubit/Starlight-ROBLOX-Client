//! Labels for the settings editor: Roblox client settings and allowlisted FastFlags worth a name. Anything not
//! listed still shows, under its raw name, in "Other".

/// (setting, group, label, description)
pub const CLIENT: &[(&str, &str, &str, &str)] = &[
    ("SavedQualityLevel", "Graphics", "Graphics quality", "Roblox's menu level: 0 = automatic, 1–10."),
    ("GraphicsQualityLevel", "Graphics", "Internal quality level", "The finer level behind the menu (1–21); not shown in Roblox's menu."),
    ("MaxQualityEnabled", "Graphics", "Maximum quality", ""),
    ("FramerateCap", "Graphics", "Frame rate limit", "Frames per second; 9999 = no limit. More than the screen shows only with Vsync off."),
    ("GraphicsOptimizationMode", "Graphics", "Graphics optimisation mode", "Raw value."),
    ("Fullscreen", "Window", "Fullscreen", ""),
    ("StartMaximized", "Window", "Start maximised", ""),
    ("StartScreenSize", "Window", "Window size at start", "Width, height."),
    ("StartScreenPosition", "Window", "Window position at start", "X, y."),
    ("MasterVolume", "Sound", "Master volume", "0–1."),
    ("VoiceChatVolume", "Sound", "Voice chat volume", "0–1."),
    ("PartyVoiceVolume", "Sound", "Party voice volume", "0–1."),
    ("MouseSensitivity", "Controls", "Mouse sensitivity", ""),
    ("MouseSensitivityFirstPerson", "Controls", "Mouse sensitivity, first person", "Horizontal, vertical."),
    ("MouseSensitivityThirdPerson", "Controls", "Mouse sensitivity, third person", "Horizontal, vertical."),
    ("CameraYInverted", "Controls", "Invert camera Y", ""),
    ("GamepadCameraSensitivity", "Controls", "Gamepad camera sensitivity", ""),
    ("HapticStrength", "Controls", "Gamepad vibration strength", "0–1."),
    ("ChatVisible", "Interface", "Chat visible", ""),
    ("PlayerListVisible", "Interface", "Player list visible", ""),
    ("PlayerNamesEnabled", "Interface", "Player names", ""),
    ("BadgeVisible", "Interface", "Badge notifications", ""),
    ("PerformanceStatsVisible", "Interface", "Performance stats", "Roblox's own stats panel."),
    ("UIScaleMultiplierHundredths", "Interface", "UI scale", "Hundredths; 0 = Roblox's default."),
    ("PreferredTransparency", "Interface", "Menu background transparency", "0–1."),
    ("PreferredTextSize", "Interface", "Text size", "Raw value."),
    ("ReducedMotion", "Interface", "Reduced motion", ""),
    ("VignetteEnabled", "Interface", "Vignette", ""),
    ("OnScreenProfilerEnabled", "Interface", "On-screen profiler", ""),
    ("MicroProfilerWebServerEnabled", "Interface", "MicroProfiler web server", ""),
];

/// (flag, group, label, description)
pub const FLAGS: &[(&str, &str, &str, &str)] = &[
    ("DFIntDebugFRMQualityLevelOverride", "Graphics", "Force quality level", "1–21; overrides the quality slider."),
    ("FIntDebugForceMSAASamples", "Graphics", "Force MSAA samples", "0, 1, 2, 4 or 8."),
    ("DFFlagTextureQualityOverrideEnabled", "Graphics", "Override texture quality", "Turns on the level below."),
    ("DFIntTextureQualityOverride", "Graphics", "Texture quality level", "0 (lowest) – 3 (highest)."),
    ("DFFlagDisableDPIScale", "Graphics", "Disable DPI scaling", ""),
    ("FFlagDebugSkyGray", "Graphics", "Grey sky", ""),
    ("DFFlagDebugPauseVoxelizer", "Graphics", "Pause voxelizer", "Stops lighting voxel updates."),
    ("FIntFRMMinGrassDistance", "Grass", "Grass distance, minimum", "Studs."),
    ("FIntFRMMaxGrassDistance", "Grass", "Grass distance, maximum", "Studs; 0 hides grass."),
    ("FIntGrassMovementReducedMotionFactor", "Grass", "Grass movement (reduced motion)", ""),
    ("DFIntCSGLevelOfDetailSwitchingDistance", "Level of detail", "Mesh detail distance", "Studs."),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL12", "Level of detail", "Mesh detail distance, level 1→2", "Studs."),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL23", "Level of detail", "Mesh detail distance, level 2→3", "Studs."),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL34", "Level of detail", "Mesh detail distance, level 3→4", "Studs."),
    ("FFlagHandleAltEnterFullscreenManually", "Other", "Alt+Enter fullscreen", ""),
    ("FFlagDebugGraphicsPreferOpenGL", "Windows renderers", "Prefer OpenGL", "Windows renderer choice; use Starlight's renderer setting instead."),
    ("FFlagDebugGraphicsPreferVulkan", "Windows renderers", "Prefer Vulkan", "Windows renderer choice; no effect on the Mac client."),
    ("FFlagDebugGraphicsPreferD3D11", "Windows renderers", "Prefer Direct3D 11", "Windows renderer choice; no effect on the Mac client."),
];

/// The value type a FastFlag name implies.
pub fn flag_kind(name: &str) -> &'static str {
    let bare = name.trim_start_matches("DF").trim_start_matches('F');
    if bare.starts_with("Flag") || name.starts_with("FFlag") || name.starts_with("DFFlag") {
        "bool"
    } else if bare.starts_with("Int") || name.starts_with("FInt") || name.starts_with("DFInt") {
        "int"
    } else {
        "string"
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn flag_kinds() {
        assert_eq!(super::flag_kind("DFFlagDisableDPIScale"), "bool");
        assert_eq!(super::flag_kind("FFlagDebugSkyGray"), "bool");
        assert_eq!(super::flag_kind("DFIntTextureQualityOverride"), "int");
        assert_eq!(super::flag_kind("FIntDebugForceMSAASamples"), "int");
        assert_eq!(super::flag_kind("FStringSomething"), "string");
    }
}
