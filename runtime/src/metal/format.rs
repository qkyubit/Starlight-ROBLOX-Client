//! MTLPixelFormat / MTLVertexFormat → VkFormat, and texel block sizes for buffer↔texture copies.

/// (VkFormat, bytes per block, block width/height in texels). Unknown formats return None.
pub fn pixel(f: u64) -> Option<(u32, u32, u32)> {
    Some(match f {
        1 => (9, 1, 1),                                    // A8Unorm (viewed with an alpha swizzle)
        10 => (9, 1, 1), 11 => (15, 1, 1), 12 => (10, 1, 1), 13 => (13, 1, 1), 14 => (14, 1, 1),
        20 => (70, 2, 1), 22 => (71, 2, 1), 23 => (74, 2, 1), 24 => (75, 2, 1), 25 => (76, 2, 1),
        30 => (16, 2, 1), 31 => (22, 2, 1), 32 => (17, 2, 1), 33 => (20, 2, 1), 34 => (21, 2, 1),
        40 => (4, 2, 1),                                   // B5G6R5Unorm
        53 => (98, 4, 1), 54 => (99, 4, 1), 55 => (100, 4, 1),
        60 => (77, 4, 1), 62 => (78, 4, 1), 63 => (81, 4, 1), 64 => (82, 4, 1), 65 => (83, 4, 1),
        70 => (37, 4, 1), 71 => (43, 4, 1), 72 => (38, 4, 1), 73 => (41, 4, 1), 74 => (42, 4, 1),
        80 => (44, 4, 1), 81 => (50, 4, 1),
        90 => (64, 4, 1), 91 => (68, 4, 1), 92 => (122, 4, 1), 93 => (123, 4, 1), 94 => (58, 4, 1),
        103 => (101, 8, 1), 104 => (102, 8, 1), 105 => (103, 8, 1),
        110 => (91, 8, 1), 112 => (92, 8, 1), 113 => (95, 8, 1), 114 => (96, 8, 1), 115 => (97, 8, 1),
        123 => (107, 16, 1), 124 => (108, 16, 1), 125 => (109, 16, 1),
        130 => (133, 8, 4), 131 => (134, 8, 4), 132 => (135, 16, 4), 133 => (136, 16, 4), 134 => (137, 16, 4),
        135 => (138, 16, 4), 140 => (139, 8, 4), 141 => (140, 8, 4), 142 => (141, 16, 4), 143 => (142, 16, 4),
        150 => (144, 16, 4), 151 => (143, 16, 4), 152 => (145, 16, 4), 153 => (146, 16, 4),
        250 => (124, 2, 1), 252 => (126, 4, 1), 253 => (127, 1, 1), 255 => (129, 4, 1), 260 => (130, 8, 1),
        261 => (130, 8, 1), 262 => (129, 4, 1),
        _ => return None,
    })
}

/// Integer (Uint/Sint) colour formats.
pub fn is_integer(f: u64) -> bool {
    matches!(f, 13 | 14 | 23 | 24 | 33 | 34 | 53 | 54 | 55 | 63 | 64 | 73 | 74 | 91 | 103 | 104 | 105 | 113 | 114 | 123 | 124 | 125)
}
pub fn is_depth(f: u64) -> bool {
    matches!(f, 250 | 252 | 255 | 260)
}
pub fn has_stencil(f: u64) -> bool {
    matches!(f, 253 | 255 | 260 | 261 | 262)
}
/// VkImageAspectFlags for views and copies.
pub fn aspect(f: u64) -> u32 {
    match f {
        250 | 252 => 2,
        253 | 261 | 262 => 4,
        255 | 260 => 2 | 4,
        _ => 1,
    }
}

pub fn vertex(f: u64) -> Option<u32> {
    Some(match f {
        1 => 20, 2 => 27, 3 => 41, 4 => 21, 5 => 28, 6 => 42, 7 => 16, 8 => 23, 9 => 37, 10 => 17, 11 => 24, 12 => 38,
        13 => 81, 14 => 88, 15 => 95, 16 => 82, 17 => 89, 18 => 96, 19 => 77, 20 => 84, 21 => 91, 22 => 78, 23 => 85,
        24 => 92, 25 => 83, 26 => 90, 27 => 97, 28 => 100, 29 => 103, 30 => 106, 31 => 109, 32 => 99, 33 => 102,
        34 => 105, 35 => 108, 36 => 98, 37 => 101, 38 => 104, 39 => 107, 40 => 65, 41 => 64, 42 => 44, 45 => 13,
        46 => 14, 47 => 9, 48 => 10, 49 => 74, 50 => 75, 51 => 70, 52 => 71, 53 => 76,
        _ => return None,
    })
}

/// MTLCompareFunction → VkCompareOp.
pub fn compare(f: u64) -> u32 {
    // Never, Less, Equal, LessEqual, Greater, NotEqual, GreaterEqual, Always: same order as Vulkan.
    f.min(7) as u32
}
/// MTLStencilOperation → VkStencilOp: Keep, Zero, Replace, IncrementClamp, DecrementClamp, Invert,
/// IncrementWrap, DecrementWrap (same order as Vulkan).
pub fn stencil_op(f: u64) -> u32 {
    f.min(7) as u32
}
/// MTLBlendFactor → VkBlendFactor.
pub fn blend_factor(f: u64) -> u32 {
    match f {
        0 => 0, 1 => 1, 2 => 2, 3 => 3, 4 => 6, 5 => 7, 6 => 4, 7 => 5, 8 => 8, 9 => 9, 10 => 14,
        11 => 10, 12 => 11, 13 => 12, 14 => 13, 15 => 15, 16 => 16, 17 => 17, 18 => 18,
        _ => 1,
    }
}
/// MTLBlendOperation → VkBlendOp: Add, Subtract, ReverseSubtract, Min, Max (same order).
pub fn blend_op(f: u64) -> u32 {
    f.min(4) as u32
}
/// MTLSamplerAddressMode → VkSamplerAddressMode.
pub fn address(f: u64) -> u32 {
    match f {
        0 => 2, // ClampToEdge
        1 => 4, // MirrorClampToEdge
        2 => 0, // Repeat
        3 => 1, // MirrorRepeat
        4 => 3, // ClampToZero → clamp to (transparent black) border
        5 => 3, // ClampToBorderColor
        _ => 2,
    }
}
